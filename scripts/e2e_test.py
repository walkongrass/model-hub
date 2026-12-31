#!/usr/bin/env python3
"""End-to-end verification of Model Hub against a local mock upstream."""
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MOCK_PORT = 9900
# 与正式网关（13456）隔开，避免测试影响正在运行的正式实例
GW_PORT = 13457
GW = "http://127.0.0.1:%d" % GW_PORT
# 测试专用二进制名，与正式进程 model-hub / Model Hub 不同名，避免按名误杀
EXE = os.path.join(ROOT, "target", "debug", "model-hub-test.exe" if os.name == "nt" else "model-hub-test")


def request(url, method="GET", body=None, token=None):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            return r.status, r.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8")


def wait_http(url, timeout=20):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1) as r:
                return
        except urllib.error.HTTPError as e:
            if e.code < 500:
                return
            time.sleep(0.2)
        except Exception:
            time.sleep(0.2)
    raise RuntimeError("service did not become ready: " + url)


def main():
    assert os.path.exists(EXE), "build first: cargo build -p gateway-cli"
    tmp = tempfile.mkdtemp(prefix="model-hub-e2e-")
    env = os.environ.copy()
    env["HTTP_PROXY"] = ""
    env["HTTPS_PROXY"] = ""
    env["ALL_PROXY"] = ""
    env["NO_PROXY"] = "127.0.0.1,localhost"

    mock = subprocess.Popen([sys.executable, os.path.join(ROOT, "scripts", "mock_upstream.py"), str(MOCK_PORT)], env=env)
    gw = subprocess.Popen([EXE, "serve", "--bind", "127.0.0.1:%d" % GW_PORT, "--data-dir", tmp],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env)
    try:
        wait_http("http://127.0.0.1:%d/v1/models" % MOCK_PORT)
        admin = ""
        deadline = time.time() + 20
        while time.time() < deadline:
            line = gw.stdout.readline()
            if not line:
                break
            print("[gw]", line.strip())
            if "Admin token:" in line:
                admin = line.strip().split("Admin token:")[-1].strip()
                break
        assert admin, "admin token missing"
        wait_http(GW + "/v1/models")

        # 1) 生成本地 Key
        status, raw = request(GW + "/api/keys", "POST", {"name": "e2e"}, admin)
        assert status == 201, (status, raw)
        local_key = json.loads(raw)["key"]
        assert local_key.startswith("sk-lh-")

        # 2) 配两个通道映射到同一个统一模型名 coder，按优先级排序
        ch_openai = {
            "id": "ch-oa", "name": "mock-openai", "virtual_model": "coder",
            "protocol": "openai", "base_url": "http://127.0.0.1:%d" % MOCK_PORT,
            "api_key": "sk-upstream-oa", "upstream_model": "mock-model-a",
            "priority": 0, "allowed_windows": [], "enabled": True, "headers": {}, "timeout_secs": 30,
        }
        ch_anth = {
            "id": "ch-anth", "name": "mock-anthropic", "virtual_model": "coder",
            "protocol": "anthropic", "base_url": "http://127.0.0.1:%d" % MOCK_PORT,
            "api_key": "sk-upstream-anth", "upstream_model": "mock-model-b",
            "priority": 10, "allowed_windows": [], "enabled": True, "headers": {}, "timeout_secs": 30,
        }
        for ch in (ch_openai, ch_anth):
            st, body = request(GW + "/api/channels", "POST", ch, admin)
            assert st == 201, (st, body)

        # 3) 连接参数测试
        st, body = request(GW + "/api/channels/test", "POST", ch_openai, admin)
        assert st == 200 and json.loads(body)["ok"], (st, body)
        print("[ok] connection test:", json.loads(body))

        # 4) 模型列表探测
        st, body = request(GW + "/api/channels/ch-oa/models", "GET", None, admin)
        assert st == 200 and "mock-model-a" in json.loads(body)["models"], (st, body)
        print("[ok] model discovery")

        # 5) Anthropic 客户端 -> OpenAI 上游（跨协议）
        st, body = request(GW + "/v1/messages", "POST", {
            "model": "coder", "max_tokens": 16,
            "system": "be brief", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200, (st, body)
        res = json.loads(body)
        assert res["content"][0]["text"] == "pong", res
        assert res["usage"]["input_tokens"] == 12, res
        print("[ok] Anthropic -> OpenAI")

        # 6) 时间窗排除高优先级通道后，自动落到次优先级通道（OpenAI 客户端 -> Anthropic 上游）
        ch_openai["allowed_windows"] = [{"start": "00:00", "end": "00:01", "days": []}]
        st, _ = request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)
        assert st == 200
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "coder", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200, (st, body)
        res = json.loads(body)
        assert res["choices"][0]["message"]["content"] == "pong", res
        assert res["usage"]["prompt_tokens"] == 15, res
        print("[ok] time-window filter + priority fallback to next channel")

        # 7) 全部通道不在时间窗 -> 429
        ch_anth["allowed_windows"] = [{"start": "00:00", "end": "00:01", "days": []}]
        st, _ = request(GW + "/api/channels/ch-anth", "PUT", ch_anth, admin)
        assert st == 200
        st, body = request(GW + "/v1/messages", "POST", {
            "model": "coder", "max_tokens": 16, "messages": [{"role": "user", "content": "ping"}]
        }, local_key)
        assert st == 429, (st, body)
        print("[ok] outside all windows -> 429")

        # 8) 恢复通道并测试流式（同协议 + 跨协议）
        for ch in (ch_openai, ch_anth):
            ch["allowed_windows"] = []
            st, _ = request(GW + "/api/channels/" + ch["id"], "PUT", ch, admin)
            assert st == 200
        for path, payload in [
            ("/v1/messages", {"model": "coder", "max_tokens": 16, "stream": True,
                              "messages": [{"role": "user", "content": "ping"}]}),
            ("/v1/chat/completions", {"model": "coder", "stream": True,
                                      "messages": [{"role": "user", "content": "ping"}]}),
        ]:
            st, body = request(GW + path, "POST", payload, local_key)
            assert st == 200 and "pong" in body, (st, body)
        print("[ok] streaming (same-protocol & cross-protocol)")

        # 9) 统计验证
        st, body = request(GW + "/api/stats/summary?days=1", "GET", None, admin)
        s = json.loads(body)
        assert st == 200 and s["total_requests"] >= 4 and s["total_out_tokens"] > 0, s
        st, body = request(GW + "/api/stats/by-channel?days=1", "GET", None, admin)
        rows = json.loads(body)
        named = {r["channel_id"] for r in rows if r["channel_id"]}
        assert st == 200 and {"ch-oa", "ch-anth"} <= named, rows
        print("[ok] stats:", s)
        for r in rows:
            print("   ", r["channel_name"], r["upstream_model"], "req=", r["requests"], "out=", r["out_tokens"])
        # 10) 请求明细分页 + 请求/响应详情
        st, body = request(GW + "/api/stats/logs?page=1&page_size=3", "GET", None, admin)
        p1 = json.loads(body)
        assert st == 200 and len(p1["items"]) == 3, (st, body)
        assert p1["page"] == 1 and p1["page_size"] == 3 and p1["total"] >= 5, p1
        assert p1["total_pages"] == (p1["total"] + 2) // 3, p1
        st, body = request(GW + "/api/stats/logs?page=2&page_size=3", "GET", None, admin)
        p2 = json.loads(body)
        assert st == 200 and p2["page"] == 2 and len(p2["items"]) == min(3, p1["total"] - 3), p2
        ids1 = {i["id"] for i in p1["items"]}
        ids2 = {i["id"] for i in p2["items"]}
        assert not (ids1 & ids2), (ids1, ids2)
        # 超出总页数时回落到最后一页
        st, body = request(GW + "/api/stats/logs?page=999&page_size=3", "GET", None, admin)
        assert st == 200 and json.loads(body)["page"] == p1["total_pages"], body

        # 非流式成功请求的详情应包含请求体与响应体
        ok_id = None
        for i in p1["items"] + p2["items"]:
            if i["status"] == 200 and i["kind"] == "request":
                st, body = request(GW + "/api/stats/logs/%d" % i["id"], "GET", None, admin)
                d = json.loads(body)
                if st == 200 and d.get("response_body") and "pong" in d["response_body"]:
                    ok_id = i["id"]
                    assert d["request_body"] and "coder" in d["request_body"], d
                    assert d["response_body"] and "pong" in d["response_body"], d
                    assert "request_body" not in i, "list should stay lightweight"
                    break
        assert ok_id, "no non-stream detail with response body found"
        # 流式日志也应保存响应明细（SSE 原文）
        found_stream = False
        for page in (1, 2, 3):
            st, body = request(GW + "/api/stats/logs?page=%d&page_size=20" % page, "GET", None, admin)
            for i in json.loads(body)["items"]:
                st2, b2 = request(GW + "/api/stats/logs/%d" % i["id"], "GET", None, admin)
                d2 = json.loads(b2) if st2 == 200 else {}
                rb = d2.get("response_body") or ""
                if d2.get("status") == 200 and ("data:" in rb or "event:" in rb):
                    assert "pong" in rb, rb[:300]
                    found_stream = True
                    break
            if found_stream:
                break
        assert found_stream, "no stream detail captured"
        st, body = request(GW + "/api/stats/logs/99999999", "GET", None, admin)
        assert st == 404, (st, body)
        print("[ok] logs pagination + request/response detail")

        # 11) 明细保留天数设置 + 手动清理
        st, body = request(GW + "/api/settings", "GET", None, admin)
        assert st == 200 and json.loads(body)["log_retention_days"] == 90, (st, body)
        st, body = request(GW + "/api/settings", "PUT", {"log_retention_days": 30}, admin)
        assert st == 200 and json.loads(body)["log_retention_days"] == 30, (st, body)
        st, body = request(GW + "/api/settings", "PUT", {"log_retention_days": 99999}, admin)
        assert st == 200 and json.loads(body)["log_retention_days"] == 3650, (st, body)
        assert request(GW + "/api/settings", "PUT", {}, admin)[0] == 400
        # 把一条明细改成 2000 年，手动清理应只删掉过期的行
        import sqlite3
        conn = sqlite3.connect(os.path.join(tmp, "gateway.db"))
        conn.execute("UPDATE usage_logs SET ts='2000-01-01T00:00:00+08:00' WHERE id=(SELECT MIN(id) FROM usage_logs)")
        conn.commit(); conn.close()
        st, body = request(GW + "/api/logs/cleanup", "POST", {}, admin)
        res = json.loads(body)
        assert st == 200 and res["deleted"] == 1, (st, body)
        st, body = request(GW + "/api/stats/logs?page=1&page_size=20", "GET", None, admin)
        assert st == 200 and json.loads(body)["total"] == p1["total"] - 1, body
        print("[ok] log retention settings + cleanup")

        # 12) 本地 Key 改名：仅改展示名，Key 仍可用，历史明细的 Key 名同步更新
        st, body = request(GW + "/api/keys", "GET", None, admin)
        key_id = [k["id"] for k in json.loads(body) if k["name"] == "e2e"][0]
        st, body = request(GW + "/api/keys/" + key_id, "PUT", {"name": "e2e-renamed"}, admin)
        assert st == 200 and json.loads(body)["name"] == "e2e-renamed", (st, body)
        assert json.loads(body)["key_plain"] == local_key, body
        assert request(GW + "/api/keys/" + key_id, "PUT", {"name": "  "}, admin)[0] == 400
        assert request(GW + "/api/keys/" + key_id, "PUT", {}, admin)[0] == 400
        assert request(GW + "/api/keys/nope", "PUT", {"name": "x"}, admin)[0] == 400
        st, body = request(GW + "/api/stats/logs?page=1&page_size=50", "GET", None, admin)
        assert all(i["local_key_name"] == "e2e-renamed" for i in json.loads(body)["items"]), body[:300]
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "coder", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200, (st, body)
        print("[ok] local key rename")

        # 13) 响应 model 统一回写为虚拟名 + 跨厂商剥离 thinking + 主通道失败自动回退
        st, body = request(GW + "/v1/messages", "POST", {
            "model": "coder", "max_tokens": 16, "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200 and json.loads(body)["model"] == "coder", (st, body)
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "coder", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200 and json.loads(body)["model"] == "coder", (st, body)

        # 停用 ch-oa，Anthropic 请求落到同为 Anthropic 协议的 ch-anth（同协议透传）
        for ch in (ch_openai, ch_anth):
            ch["allowed_windows"] = []
        ch_openai["enabled"] = False
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        # mock 上游会拒绝带 thinking 块的请求，能成功说明网关已剥离别家签名
        th_body = {
            "model": "coder", "max_tokens": 16,
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "internal", "signature": "sig-from-other-vendor"},
                    {"type": "text", "text": "hello"},
                ]},
                {"role": "user", "content": "ping"},
            ],
        }
        st, body = request(GW + "/v1/messages", "POST", th_body, local_key)
        assert st == 200 and json.loads(body)["model"] == "coder" and "pong" in body, (st, body)
        th_body["stream"] = True
        st, body = request(GW + "/v1/messages", "POST", th_body, local_key)
        assert st == 200 and '"model":"coder"' in body.replace(" ", "") and "pong" in body, (st, body[:400])
        ch_openai["enabled"] = True
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        print("[ok] model rewrite (json & sse) + thinking strip for non-official vendor")

        # 自动回退：高优先级通道不可达时自动尝试下一条；全部失败返回 502 并带最后错误
        bad = {"id": "ch-dead", "name": "dead", "virtual_model": "fallback-demo", "protocol": "openai",
               "base_url": "http://127.0.0.1:19999", "api_key": "x", "upstream_model": "dead-model",
               "priority": 0, "allowed_windows": [], "enabled": True, "headers": {}, "timeout_secs": 5}
        good = {"id": "ch-good", "name": "good", "virtual_model": "fallback-demo", "protocol": "openai",
                "base_url": "http://127.0.0.1:%d" % MOCK_PORT, "api_key": "sk-upstream-oa",
                "upstream_model": "mock-model-a", "priority": 10, "allowed_windows": [], "enabled": True,
                "headers": {}, "timeout_secs": 30}
        for ch in (bad, good):
            st, body = request(GW + "/api/channels", "POST", ch, admin)
            assert st == 201, (st, body)
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "fallback-demo", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200 and "pong" in body and json.loads(body)["model"] == "fallback-demo", (st, body)
        st, body = request(GW + "/api/stats/logs?page=1&page_size=2", "GET", None, admin)
        last2 = json.loads(body)["items"]
        assert last2[0]["channel_name"] == "good" and last2[0]["status"] == 200, last2
        assert last2[1]["channel_name"] == "dead" and last2[1]["status"] == 502 and last2[1]["error"], last2
        dead2 = dict(bad, id="ch-dead2", name="dead2", virtual_model="dead-only", priority=0)
        dead3 = dict(bad, id="ch-dead3", name="dead3", virtual_model="dead-only", priority=1)
        for ch in (dead2, dead3):
            assert request(GW + "/api/channels", "POST", ch, admin)[0] == 201
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "dead-only", "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 502 and "all 2 candidate channels failed" in body, (st, body)
        print("[ok] auto fallback to next channel + all-failed 502")

        # 14) 跨协议流式：上游思考过程以 reasoning_content 透出（保持连接有数据）
        ch_openai["enabled"] = False
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        st, body = request(GW + "/v1/chat/completions", "POST", {
            "model": "coder", "stream": True, "messages": [{"role": "user", "content": "ping"}],
        }, local_key)
        assert st == 200 and "reasoning_content" in body and "pondering" in body and "pong" in body, (st, body[:600])
        ch_openai["enabled"] = True
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        print("[ok] thinking streamed as reasoning_content")

        # 15) 按日期×模型用量聚合 + 通道实时状态
        st, body = request(GW + "/api/stats/by-day?days=30", "GET", None, admin)
        by_day = json.loads(body)
        assert st == 200 and isinstance(by_day, list) and len(by_day) > 0, (st, body[:300])
        for row in by_day:
            assert set(["date", "virtual_model", "requests", "in_tokens", "out_tokens", "cache_read_tokens", "tokens"]) <= set(row.keys()), row
            assert row["tokens"] == row["in_tokens"] + row["out_tokens"] + row["cache_read_tokens"], row
        assert [r["date"] for r in by_day] == sorted(r["date"] for r in by_day), "dates must be sorted"
        st, body = request(GW + "/api/stats/summary?days=30", "GET", None, admin)
        assert st == 200 and 0 <= json.loads(body)["cache_hit_rate"] <= 100, body
        st, body = request(GW + "/api/channels/status", "GET", None, admin)
        statuses = json.loads(body)
        assert st == 200 and len(statuses) >= 3, (st, body[:300])
        for cs in statuses:
            assert set(["id", "name", "virtual_model", "upstream_model", "protocol", "base_url",
                        "enabled", "priority", "allowed_windows", "disable_thinking", "available_now", "status_text"]) <= set(cs.keys()), cs
            assert cs["available_now"] == (cs["enabled"] and (not cs["allowed_windows"])), cs
        target = [cs for cs in statuses if cs["id"] == "ch-oa"][0]
        ch_openai["enabled"] = False
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        st, body = request(GW + "/api/channels/status", "GET", None, admin)
        off = [cs for cs in json.loads(body) if cs["id"] == "ch-oa"][0]
        assert off["status_text"] == "已停用" and off["available_now"] is False, off
        ch_openai["enabled"] = True
        assert request(GW + "/api/channels/ch-oa", "PUT", ch_openai, admin)[0] == 200
        print("[ok] by-day model usage + channel realtime status")

        print("\nALL E2E CHECKS PASSED")
    finally:
        gw.terminate()
        mock.terminate()
        try:
            gw.wait(timeout=5)
            mock.wait(timeout=5)
        except subprocess.TimeoutExpired:
            gw.kill()
            mock.kill()


if __name__ == "__main__":
    main()
