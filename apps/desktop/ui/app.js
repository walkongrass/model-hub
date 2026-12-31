let ADMIN = "";
let ADDR = "http://127.0.0.1:13456";
let editingId = null;
let channels = [];
let keys = [];
let vendorTemplates = [];
let logsPage = 1;
let logsPageSize = 20;
let chFilter = { status: "all", vendor: "all", q: "" };
let usageChartMetric = "tokens";
let lastUsageRows = [];
let usageChartGranularity = "day";
let statsAutoTimer = null;
let statsLoading = false;

const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const fmt = (n) => (Number(n) || 0).toLocaleString("zh-CN");
const fmtCompact = (n) => {
  const v = Number(n) || 0, a = Math.abs(v);
  if (a >= 1e8) return (v / 1e8).toFixed(2) + "亿";
  if (a >= 1e6) return (v / 1e6).toFixed(2) + "百万";
  if (a >= 1e4) return (v / 1e4).toFixed(2) + "万";
  return fmt(v);
};
const CHART_COLORS = ["#4f8cff", "#35c98b", "#f0b354", "#a87bff", "#f26d7d", "#38c6d9", "#e07be0", "#9fb4d8", "#8b9ab3"];
const DAY_NAMES = ["日", "一", "二", "三", "四", "五", "六"];
function formatWindows(ws) {
  if (!ws || !ws.length) return "全天";
  return ws.map((w) => `${w.start}-${w.end}` +
    (w.days && w.days.length ? `（周${w.days.map((d) => DAY_NAMES[d] ?? d).join("")}）` : "")).join("; ");
}
const prettyJson = (s) => {
  if (s == null) return "";
  try { return JSON.stringify(JSON.parse(s), null, 2); } catch { return String(s); }
};

async function init() {
  try {
    if (window.__TAURI_INTERNALS__) {
      ADMIN = await window.__TAURI_INTERNALS__.invoke("admin_token");
      ADDR = await window.__TAURI_INTERNALS__.invoke("gateway_addr");
      $("app-version").textContent = "v" + await window.__TAURI_INTERNALS__.invoke("app_version");
    }
  } catch (e) {
    console.warn("Tauri invoke unavailable", e);
  }
  if (!ADMIN) {
    ADMIN = localStorage.getItem("model_hub_admin") || "";
    if (!ADMIN) ADMIN = prompt("请输入管理令牌（启动服务时输出）:") || "";
    localStorage.setItem("model_hub_admin", ADMIN);
  }
  $("gateway-addr").textContent = ADDR;
  $("admin-token").textContent = ADMIN;
  $("copy-admin").onclick = () => navigator.clipboard?.writeText(ADMIN);

  $("ch-filter-status").onchange = (e) => { chFilter.status = e.target.value; renderChannels(); };
  $("ch-filter-vendor").onchange = (e) => { chFilter.vendor = e.target.value; renderChannels(); };
  $("ch-filter-q").oninput = (e) => { chFilter.q = e.target.value; renderChannels(); };
  $("ch-filter-clear").onclick = () => { chFilter = { status: "all", vendor: "all", q: "" }; renderChannelFilters(); renderChannels(); };

  document.querySelectorAll(".tab").forEach((t) => {
    t.onclick = () => {
      document.querySelectorAll(".tab").forEach((x) => x.classList.remove("active"));
      document.querySelectorAll(".panel").forEach((x) => x.classList.remove("active"));
      t.classList.add("active");
      $("tab-" + t.dataset.tab).classList.add("active");
      if (t.dataset.tab === "stats") loadStats();
    };
  });

  $("channel-form").onsubmit = async (e) => {
    e.preventDefault();
    const rows = parseBatch();
    try {
      if (rows.length) {
        const base = formChannel();
        const errors = [];
        let ok = 0;
        for (let i = 0; i < rows.length; i++) {
          const ch = {
            ...base,
            id: "",
            virtual_model: rows[i].virtualModel,
            upstream_model: rows[i].upstreamModel,
            priority: base.priority + i,
            name: base.name ? `${base.name} · ${rows[i].virtualModel}` : rows[i].virtualModel,
          };
          try {
            await api("/api/channels", { method: "POST", body: JSON.stringify(ch) });
            ok++;
          } catch (err) {
            errors.push(`第 ${i + 1} 行（${rows[i].virtualModel} → ${rows[i].upstreamModel}）：${err.message}`);
          }
        }
        const msg = `批量保存完成：成功 ${ok} 条` + (errors.length ? `，失败 ${errors.length} 条\n` + errors.join("\n") : "");
        showNotice(errors.length ? "err" : "ok", msg);
        if (ok > 0) {
          editingId = null;
          $("form-title").textContent = "新增通道";
          $("f-batch").value = "";
          syncBatchMode();
          await loadChannels();
        }
        return;
      }
      const saved = await api("/api/channels", { method: "POST", body: JSON.stringify(formChannel()) });
      showNotice("notice", "已保存通道：" + saved.id);
      editingId = null;
      $("form-title").textContent = "新增通道";
      await loadChannels();
    } catch (err) {
      showNotice("err", "保存失败：" + err.message);
    }
  };
  $("reset-form").onclick = resetForm;
  $("f-auth-mode").onchange = syncAuthMode;
  syncAuthMode();
  $("f-vendor-template").onchange = applyVendorTemplate;
  $("f-batch").oninput = syncBatchMode;
  syncBatchMode();
  $("btn-test-form").onclick = () => testConnection(formChannel());
  $("btn-models-form").onclick = () => fetchModels(editingId ? editingId : formChannel());

  $("btn-create-key").onclick = createKey;
  $("btn-refresh-stats").onclick = () => loadStats();
  $("stats-days").onchange = () => loadStats();
  $("stats-auto").onchange = () => { saveStatsPrefs(); setupAutoRefresh(); };
  $("stats-interval").onchange = () => { saveStatsPrefs(); setupAutoRefresh(); };
  loadStatsPrefs();
  setupAutoRefresh();
  $("chart-granularity").onchange = (e) => {
    usageChartGranularity = e.target.value === "hour" ? "hour" : "day";
    updateChartDaysOptions();
    updateChartTitle();
    loadStats();
  };
  $("chart-days").onchange = () => loadStats();
  $("chart-metric").onchange = (e) => { usageChartMetric = e.target.value; renderUsageChart(lastUsageRows, usageChartMetric); };
  updateChartDaysOptions();
  updateChartTitle();
  let chartResizeTimer = null;
  const redrawChart = () => {
    clearTimeout(chartResizeTimer);
    chartResizeTimer = setTimeout(() => renderUsageChart(lastUsageRows, usageChartMetric), 60);
  };
  if (typeof ResizeObserver !== "undefined") {
    let lastChartW = 0;
    new ResizeObserver((entries) => {
      const w = Math.round(entries[0]?.contentRect?.width || 0);
      if (w > 0 && w !== lastChartW) { lastChartW = w; redrawChart(); }
    }).observe($("usage-chart"));
  } else {
    window.addEventListener("resize", redrawChart);
  }
  document.querySelectorAll(".subtab").forEach((t) => {
    t.onclick = () => {
      document.querySelectorAll(".subtab").forEach((x) => x.classList.remove("active"));
      document.querySelectorAll("#tab-stats .subpanel").forEach((x) => x.classList.remove("active"));
      t.classList.add("active");
      $("stats-sub-" + t.dataset.subtab).classList.add("active");
      if (t.dataset.subtab === "overview") renderUsageChart(lastUsageRows, usageChartMetric);
    };
  });
  await Promise.all([loadChannels(), loadKeys()]);
  renderSnippets();
  await loadStats();
}

async function api(path, opts = {}) {
  const headers = { Authorization: "Bearer " + ADMIN };
  if (opts.body) headers["Content-Type"] = "application/json";
  const r = await fetch(ADDR + path, { ...opts, headers });
  if (r.status === 204) return null;
  const text = await r.text();
  let data = text;
  try { data = JSON.parse(text); } catch {}
  if (!r.ok) {
    const msg = typeof data === "object"
      ? (typeof data.error === "string" ? data.error : (data.error?.message || JSON.stringify(data)))
      : text;
    throw new Error(msg || ("HTTP " + r.status));
  }
  return data;
}

function showNotice(kind, content) {
  const el = $("test-output");
  el.className = "notice " + kind;
  el.textContent = content;
}

function syncAuthMode() {
  const isToken = $("f-auth-mode").value === "token";
  $("f-key-label").childNodes[0].textContent = isToken ? "上游 Token（AUTH_TOKEN）" : "上游 API Key";
  $("f-key").placeholder = isToken
    ? "对应 ANTHROPIC_AUTH_TOKEN / Bearer Token，本地模型可留空"
    : "本地模型可留空";
}

function formChannel() {
  const windows = $("f-windows").value.split(";").map((s) => s.trim()).filter(Boolean).map((s) => {
    const [start, end] = s.split("-").map((x) => (x || "").trim());
    return { start, end, days: [] };
  });
  return {
    id: editingId || "",
    name: $("f-name").value.trim(),
    virtual_model: $("f-virtual").value.trim(),
    protocol: $("f-protocol").value,
    base_url: $("f-base").value.trim(),
    api_key: $("f-key").value.trim(),
    auth_mode: $("f-auth-mode").value,
    upstream_model: $("f-upstream").value.trim(),
    priority: Number($("f-priority").value || 0),
    allowed_windows: windows,
    enabled: $("f-enabled").checked,
    disable_thinking: $("f-no-thinking").checked,
    headers: {},
    timeout_secs: 120,
  };
}

function vendorKey(ch) {
  return [ch.protocol, ch.base_url, ch.api_key || "", ch.auth_mode || "api_key"].join("|");
}

function renderVendorTemplates() {
  const seen = new Set();
  vendorTemplates = [];
  for (const c of channels) {
    const k = vendorKey(c);
    if (!seen.has(k)) {
      seen.add(k);
      vendorTemplates.push({
        protocol: c.protocol,
        base_url: c.base_url,
        api_key: c.api_key || "",
        auth_mode: c.auth_mode || "api_key",
        label: `${c.name}（${c.protocol} · ${c.base_url}）`,
      });
    }
  }
  const sel = $("f-vendor-template");
  const cur = sel.value;
  sel.innerHTML = '<option value="">自定义（新建厂商配置）</option>' +
    vendorTemplates.map((t, i) => `<option value="${i}">${esc(t.label)}</option>`).join("");
  if (cur && vendorTemplates[Number(cur)]) sel.value = cur;
}

function applyVendorTemplate() {
  const sel = $("f-vendor-template");
  if (sel.value === "") {
    resetForm();
    return;
  }
  const t = vendorTemplates[Number(sel.value)];
  if (!t) return;
  $("f-protocol").value = t.protocol;
  $("f-base").value = t.base_url;
  $("f-key").value = t.api_key;
  $("f-auth-mode").value = t.auth_mode;
  syncAuthMode();
}

function parseBatch() {
  return $("f-batch").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean).map((line) => {
    const idx = line.indexOf("=");
    if (idx > 0) {
      return { virtualModel: line.slice(0, idx).trim(), upstreamModel: line.slice(idx + 1).trim() };
    }
    return { virtualModel: $("f-virtual").value.trim(), upstreamModel: line };
  }).filter((r) => r.virtualModel && r.upstreamModel);
}

function syncBatchMode() {
  const on = parseBatch().length > 0;
  $("f-virtual").required = !on;
  $("f-upstream").required = !on;
}

function fillForm(ch) {
  editingId = ch.id;
  $("form-title").textContent = "编辑通道：" + ch.name;
  $("f-vendor-template").value = "";
  $("f-batch").value = "";
  syncBatchMode();
  $("f-name").value = ch.name;
  $("f-virtual").value = ch.virtual_model;
  $("f-protocol").value = ch.protocol;
  $("f-base").value = ch.base_url;
  $("f-auth-mode").value = ch.auth_mode || "api_key";
  $("f-key").value = ch.api_key || "";
  syncAuthMode();
  $("f-upstream").value = ch.upstream_model;
  $("f-priority").value = ch.priority;
  $("f-windows").value = (ch.allowed_windows || []).map((w) => w.start + "-" + w.end).join(";");
  $("f-enabled").checked = ch.enabled;
  $("f-no-thinking").checked = !!ch.disable_thinking;
}

function resetForm() {
  editingId = null;
  $("form-title").textContent = "新增通道";
  $("channel-form").reset();
  $("f-vendor-template").value = "";
  $("f-batch").value = "";
  $("f-priority").value = 0;
  $("f-auth-mode").value = "api_key";
  syncAuthMode();
  syncBatchMode();
  $("f-enabled").checked = true;
  $("f-no-thinking").checked = false;
  $("test-output").className = "notice hidden";
}

function vendorOf(ch) {
  try { return new URL(ch.base_url).host || ch.base_url; } catch { return ch.base_url; }
}

function renderChannelFilters() {
  const sel = $("ch-filter-vendor");
  const hosts = [...new Set(channels.map(vendorOf))].sort();
  if (chFilter.vendor !== "all" && !hosts.includes(chFilter.vendor)) chFilter.vendor = "all";
  sel.innerHTML = '<option value="all">全部通道商</option>' +
    hosts.map((h) => `<option value="${esc(h)}">${esc(h)}</option>`).join("");
  sel.value = chFilter.vendor;
  $("ch-filter-status").value = chFilter.status;
  $("ch-filter-q").value = chFilter.q;
}

function visibleChannels() {
  const q = chFilter.q.trim().toLowerCase();
  return channels.filter((c) => {
    if (chFilter.status === "on" && !c.enabled) return false;
    if (chFilter.status === "off" && c.enabled) return false;
    if (chFilter.vendor !== "all" && vendorOf(c) !== chFilter.vendor) return false;
    if (q) {
      const hit = [c.virtual_model, c.upstream_model, c.name].some((v) => String(v || "").toLowerCase().includes(q));
      if (!hit) return false;
    }
    return true;
  });
}

function renderChannels() {
  const el = $("channel-list");
  const list = visibleChannels();
  const filtering = chFilter.status !== "all" || chFilter.vendor !== "all" || chFilter.q.trim() !== "";
  $("ch-filter-count").textContent = filtering ? `显示 ${list.length} / ${channels.length} 条通道` : `共 ${channels.length} 条通道`;
  if (!channels.length) {
    el.innerHTML = '<div class="hint">还没有通道。在左侧填写厂商地址与统一模型名后保存。</div>';
    return;
  }
  if (!list.length) {
    el.innerHTML = '<div class="hint">没有符合筛选条件的通道，试试调整或重置筛选。</div>';
    return;
  }
  el.innerHTML = list.map((c) => `
    <div class="item${c.enabled ? "" : " disabled"}">
      <div class="item-head">
        <div class="item-title">${esc(c.name)}<span class="vm">${esc(c.virtual_model)}</span></div>
        <span class="badge ${c.enabled ? "on" : "off"}">${c.enabled ? "启用" : "停用"}</span>
      </div>
      <div class="item-sub">${esc(c.protocol)} · ${esc(vendorOf(c))} · ${c.auth_mode === "token" ? "Bearer Token" : "API Key"} · ${esc(c.base_url)} → ${esc(c.upstream_model)}${c.disable_thinking ? " · 已关闭思考" : ""}</div>
      <div class="item-sub">优先级 ${c.priority} · 时间窗 ${(c.allowed_windows || []).length ? esc(c.allowed_windows.map((w) => w.start + "-" + w.end).join("; ")) : "全天"}</div>
      <div class="actions">
        <button class="mini ${c.enabled ? "" : "primary"}" data-toggle-ch="${esc(c.id)}">${c.enabled ? "停用" : "启用"}</button>
        <button class="mini" data-edit="${esc(c.id)}">编辑</button>
        <button class="mini danger" data-del="${esc(c.id)}">删除</button>
      </div>
    </div>`).join("");
  el.querySelectorAll("[data-toggle-ch]").forEach((b) => b.onclick = () => toggleChannel(b.dataset.toggleCh, b));
  el.querySelectorAll("[data-test]").forEach((b) => b.onclick = () => testConnection(channels.find((c) => c.id === b.dataset.test)));
  el.querySelectorAll("[data-models]").forEach((b) => b.onclick = () => fetchModels(b.dataset.models));
  el.querySelectorAll("[data-edit]").forEach((b) => b.onclick = () => fillForm(channels.find((c) => c.id === b.dataset.edit)));
  el.querySelectorAll("[data-del]").forEach((b) => b.onclick = async () => {
    if (!confirm("确认删除通道 " + b.dataset.del + "？")) return;
    await api("/api/channels/" + encodeURIComponent(b.dataset.del), { method: "DELETE" });
    if (editingId === b.dataset.del) resetForm();
    await loadChannels();
  });
}

async function toggleChannel(id, btn) {
  const c = channels.find((x) => x.id === id);
  if (!c) return;
  const next = !c.enabled;
  if (btn) { btn.disabled = true; btn.textContent = next ? "启用中…" : "停用中…"; }
  try {
    await api("/api/channels/" + encodeURIComponent(id), { method: "PUT", body: JSON.stringify({ ...c, enabled: next }) });
  } catch (err) {
    alert((next ? "启用" : "停用") + "失败：" + err.message);
  }
  await loadChannels();
}

async function loadChannels() {
  channels = await api("/api/channels");
  renderVendorTemplates();
  renderChannelFilters();
  renderChannels();
}

async function testConnection(ch) {
  showNotice("", "正在测试 " + ch.base_url + " ...");
  try {
    const r = await api("/api/channels/test", { method: "POST", body: JSON.stringify(ch) });
    const lines = [`连接成功 · HTTP ${r.status} · ${r.latency_ms}ms`, "实际模型: " + (r.model || "(未返回)")];
    showNotice("ok", lines.join("\n"));
  } catch (err) {
    showNotice("err", "连接失败：" + err.message);
  }
}

async function fetchModels(target) {
  try {
    let models;
    if (typeof target === "string") {
      const r = await api("/api/channels/" + encodeURIComponent(target) + "/models");
      models = r.models || [];
    } else {
      const r = await api("/api/channels/models/probe", { method: "POST", body: JSON.stringify(target) });
      models = r.models || [];
    }
    showNotice(models.length ? "ok" : "", "上游模型列表 (" + models.length + "):\n"
      + (models.join("\n") || "该厂商未提供 /models 列表，请手动填写上游真实模型名"));
  } catch (err) {
    showNotice("err", "获取模型列表失败：" + err.message + "\n（该厂商可能不支持 /models 接口，可手动填写上游真实模型名后测试或保存）");
  }
}

async function loadKeys() {
  keys = await api("/api/keys");
  const el = $("key-list");
  el.innerHTML = keys.length ? keys.map((k) => {
    const plain = k.key_plain;
    const masked = plain ? plain.slice(0, 8) + "…" + plain.slice(-4) : "（旧版 Key，明文未保存）";
    return `
    <div class="item">
      <div class="item-head">
        <div class="item-title">${esc(k.name)} <span class="badge">${esc(k.id)}</span></div>
        <div>
          <button class="mini" data-rename="${esc(k.id)}">改名</button>
          <button class="mini secondary" data-toggle="${esc(k.id)}">${plain ? "显示明文" : "补录明文"}</button>
          <button class="mini" data-copy="${esc(k.id)}" ${plain ? "" : "disabled"}>复制</button>
          <button class="mini danger" data-del="${esc(k.id)}">删除</button>
        </div>
      </div>
      <div class="item-sub key-plain" id="kp-${esc(k.id)}">${esc(masked)}</div>
      <div class="item-sub">创建于 ${esc(k.created_at)}</div>
    </div>`;
  }).join("") : '<div class="hint">尚未生成本地 Key。</div>';
  el.querySelectorAll("[data-rename]").forEach((b) => b.onclick = () => renameKey(b.dataset.rename));
  el.querySelectorAll("[data-toggle]").forEach((b) => b.onclick = () => toggleKey(b.dataset.toggle));
  el.querySelectorAll("[data-copy]").forEach((b) => b.onclick = () => copyKey(b.dataset.copy));
  el.querySelectorAll("[data-del]").forEach((b) => b.onclick = async () => {
    if (!confirm("删除本地 Key " + b.dataset.del + "？")) return;
    await api("/api/keys/" + encodeURIComponent(b.dataset.del), { method: "DELETE" });
    await loadKeys();
  });
}

async function renameKey(id) {
  const k = keys.find((x) => x.id === id);
  if (!k) return;
  const next = prompt("修改 Key 名称（仅改展示名，不影响 Key 本身与已保存的明文）", k.name);
  if (next === null) return;
  const name = next.trim();
  if (!name) { alert("名称不能为空"); return; }
  if (name === k.name) return;
  try {
    await api("/api/keys/" + encodeURIComponent(id), { method: "PUT", body: JSON.stringify({ name }) });
  } catch (err) {
    alert("改名失败：" + err.message);
  }
  await Promise.all([loadKeys(), loadStats()]);
}

function toggleKey(id) {
  const k = keys.find((x) => x.id === id);
  const el = $("kp-" + id);
  if (!k || !el) return;
  if (!k.key_plain) {
    const input = prompt("该 Key 创建于旧版本，明文未保存。\n请把客户端里正在使用的完整 Key 粘贴到这里补录（保存后即可随时查看）：");
    if (!input) return;
    api("/api/keys/" + encodeURIComponent(id), { method: "PUT", body: JSON.stringify({ key: input.trim() }) })
      .then(() => loadKeys())
      .catch((err) => showNotice("err", "补录失败：" + err.message));
    return;
  }
  const shown = el.dataset.shown === "1";
  el.dataset.shown = shown ? "0" : "1";
  el.textContent = shown ? k.key_plain.slice(0, 8) + "…" + k.key_plain.slice(-4) : k.key_plain;
  const btn = document.querySelector(`[data-toggle="${id}"]`);
  if (btn) btn.textContent = shown ? "显示明文" : "隐藏";
}

async function copyKey(id) {
  const k = keys.find((x) => x.id === id);
  if (!k?.key_plain) return;
  try {
    await navigator.clipboard.writeText(k.key_plain);
  } catch {
    // WebView 剪贴板不可用时降级
    const ta = document.createElement("textarea");
    ta.value = k.key_plain;
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
  }
  const el = $("kp-" + id);
  if (el) {
    el.dataset.shown = "1";
    el.textContent = k.key_plain;
    const btn = document.querySelector(`[data-toggle="${id}"]`);
    if (btn) btn.textContent = "隐藏";
  }
  showNotice("ok", "已复制 Key：" + k.name + "（" + k.id + "）");
}

async function createKey() {
  const name = $("key-name").value.trim() || "default";
  const r = await api("/api/keys", { method: "POST", body: JSON.stringify({ name }) });
  $("new-key").className = "notice ok";
  $("new-key").textContent = "已创建（明文已保存，可在列表中随时查看/复制）：\n" + r.key;
  $("key-name").value = "";
  await loadKeys();
  renderSnippets();
}

function renderSnippets() {
  const first = keys.find((k) => k.key_plain);
  const key = first ? first.key_plain : "<在「本地 API Key」页生成的 sk-lh-...>";
  $("snippet-cc").textContent =
`export ANTHROPIC_BASE_URL="${ADDR}"
export ANTHROPIC_AUTH_TOKEN="${key}"
export ANTHROPIC_MODEL="coder"
unset ANTHROPIC_API_KEY
claude`;
  $("snippet-codex").textContent =
`export OPENAI_BASE_URL="${ADDR}/v1"
export OPENAI_API_KEY="${key}"
codex`;
}

function updateChartDaysOptions() {
  const sel = $("chart-days");
  const current = sel.value;
  const options = usageChartGranularity === "hour"
    ? [[1, "近 1 天"], [3, "近 3 天"], [7, "近 7 天"]]
    : [[7, "近 7 天"], [30, "近 30 天"], [90, "近 90 天"], [365, "近 1 年"]];
  sel.innerHTML = options.map(([value, label]) => `<option value="${value}">${label}</option>`).join("");
  if (options.some(([value]) => String(value) === current)) sel.value = current;
}

function updateChartTitle() {
  $("usage-chart-title").textContent = usageChartGranularity === "hour"
    ? "按小时 × 模型用量"
    : "按日期 × 模型用量";
}

function renderUsageChart(rows, metric) {
  const el = $("usage-chart"), legend = $("usage-chart-legend");
  // 容器隐藏时 clientWidth=0，若按回退宽度渲染会在切回后被 CSS 拉伸放大
  if (!el || el.clientWidth < 1) return;
  if (!rows || !rows.length) {
    el.innerHTML = `<div class="hint">暂无${usageChartGranularity === "hour" ? "按小时" : "按日期"}的用量数据。</div>`;
    legend.innerHTML = "";
    return;
  }
  const dates = [...new Set(rows.map((r) => r.date))].sort();
  const val = (r) => metric === "requests" ? r.requests : r.tokens;
  const totals = {};
  for (const r of rows) totals[r.virtual_model] = (totals[r.virtual_model] || 0) + val(r);
  let models = Object.keys(totals).sort((a, b) => totals[b] - totals[a]);
  const extra = models.length > 8 ? models.slice(8) : [];
  if (extra.length) models = models.slice(0, 8).concat("其他");
  const nameOf = (m) => extra.includes(m) ? "其他" : m;
  const data = dates.map((d) => {
    const parts = {};
    let total = 0;
    for (const r of rows) {
      if (r.date !== d) continue;
      const n = nameOf(r.virtual_model), v = val(r);
      parts[n] = (parts[n] || 0) + v;
      total += v;
    }
    return { date: d, parts, total };
  });
  const max = Math.max(1, ...data.map((d) => d.total));
  // 小时粒度或较长日期范围允许横向滚动，避免柱体被压得过细。
  const H = 280, L = 60, R = 12, T = 14, B = 42;
  const W = Math.max(Math.round(el.clientWidth), L + R + data.length * 18);
  const plotW = W - L - R, plotH = H - T - B;
  const slot = plotW / Math.max(1, data.length);
  const barW = Math.max(4, Math.min(28, slot * 0.68));
  let svg = `<svg viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" class="usage-bar-svg" role="img" aria-label="${usageChartGranularity === "hour" ? "按小时" : "按日期"}与模型的用量柱状图">`;
  for (let i = 0; i <= 4; i++) {
    const y = T + plotH - (i / 4) * plotH;
    svg += `<line x1="${L}" y1="${y.toFixed(1)}" x2="${W - R}" y2="${y.toFixed(1)}" stroke="var(--border)" stroke-width="1"/>`;
    svg += `<text x="${L - 8}" y="${(y + 4).toFixed(1)}" text-anchor="end" fill="var(--muted)" font-size="11">${esc(fmtCompact(max * i / 4))}</text>`;
  }
  const labelCapacity = Math.max(4, Math.floor(plotW / 100));
  const labelStep = Math.max(1, Math.ceil(data.length / labelCapacity));
  data.forEach((d, i) => {
    const x = L + i * slot + (slot - barW) / 2;
    let y = T + plotH;
    models.forEach((m, mi) => {
      const v = d.parts[m] || 0;
      if (v <= 0) return;
      const h = (v / max) * plotH;
      y -= h;
      svg += `<rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${barW.toFixed(1)}" height="${Math.max(1, h).toFixed(1)}" fill="${CHART_COLORS[mi % CHART_COLORS.length]}"><title>${esc(d.date)} · ${esc(m)}：${esc(fmt(v))}${metric === "requests" ? " 次" : " token"}</title></rect>`;
    });
    if (i % labelStep === 0 || i === data.length - 1) {
      const label = usageChartGranularity === "hour" ? d.date.slice(5, 16) : d.date.slice(5);
      svg += `<text x="${(x + barW / 2).toFixed(1)}" y="${H - 22}" text-anchor="middle" fill="var(--muted)" font-size="11">${esc(label)}</text>`;
    }
  });
  svg += "</svg>";
  el.innerHTML = svg;
  legend.innerHTML = models.map((m, mi) =>
    `<span class="legend-item"><i style="background:${CHART_COLORS[mi % CHART_COLORS.length]}"></i>${esc(m)}</span>`).join("");
}

const STATS_PREFS_KEY = "model_hub_stats_prefs";
const STATS_PREFS_DEFAULT = { auto: true, interval: 10 };

function loadStatsPrefs() {
  let prefs = { ...STATS_PREFS_DEFAULT };
  try {
    const raw = localStorage.getItem(STATS_PREFS_KEY);
    if (raw) {
      const saved = JSON.parse(raw);
      if (typeof saved.auto === "boolean") prefs.auto = saved.auto;
      if ([10, 30, 60, 300].includes(Number(saved.interval))) prefs.interval = Number(saved.interval);
    }
  } catch (e) {
    console.warn("read stats prefs failed", e);
  }
  $("stats-auto").checked = prefs.auto;
  $("stats-interval").value = String(prefs.interval);
  return prefs;
}

function saveStatsPrefs() {
  try {
    localStorage.setItem(STATS_PREFS_KEY, JSON.stringify({
      auto: $("stats-auto").checked,
      interval: Number($("stats-interval").value) || STATS_PREFS_DEFAULT.interval,
    }));
  } catch (e) {
    console.warn("save stats prefs failed", e);
  }
}

function setupAutoRefresh() {
  if (statsAutoTimer) { clearInterval(statsAutoTimer); statsAutoTimer = null; }
  if (!$("stats-auto") || !$("stats-auto").checked) return;
  const sec = Number($("stats-interval")?.value) || STATS_PREFS_DEFAULT.interval;
  statsAutoTimer = setInterval(() => {
    if (!$("stats-auto").checked) { clearInterval(statsAutoTimer); statsAutoTimer = null; return; }
    loadStats(true);
  }, sec * 1000);
}

async function loadStats(silent = false) {
  if (statsLoading) return;
  statsLoading = true;
  const days = $("stats-days").value;
  const chartDays = $("chart-days").value;
  const granularity = $("chart-granularity").value === "hour" ? "hour" : "day";
  try {
    const [s, rows, logs, cfg, usageRows, statuses] = await Promise.all([
      api("/api/stats/summary?days=" + days),
      api("/api/stats/by-channel?days=" + days),
      api("/api/stats/logs?page=" + logsPage + "&page_size=" + logsPageSize),
      api("/api/settings"),
      api("/api/stats/by-time?days=" + chartDays + "&granularity=" + granularity),
      api("/api/channels/status"),
    ]);
    if (document.activeElement !== $("log-retention")) $("log-retention").value = cfg.log_retention_days;
    logsPage = logs.page || 1;
    lastUsageRows = usageRows || [];
    usageChartGranularity = granularity;
    $("stats-last").textContent = "更新于 " + new Date().toLocaleTimeString("zh-CN", { hour12: false });
    $("summary-cards").innerHTML = [
      ["总请求数", fmtCompact(s.total_requests)],
      ["成功 / 失败", fmtCompact(s.success_requests) + " / " + fmtCompact(s.failed_requests)],
      ["输入 Token", fmtCompact(s.total_in_tokens)],
      ["输出 Token", fmtCompact(s.total_out_tokens)],
      ["缓存读取", fmtCompact(s.total_cache_read_tokens)],
      ["缓存命中率", Number(s.cache_hit_rate || 0).toFixed(2) + " %"],
      ["平均耗时", fmt(s.avg_latency_ms) + " ms"],
    ].map(([k, v]) => `<div class="metric"><div class="k">${k}</div><div class="v">${v}</div></div>`).join("");

    const statusById = new Map(statuses.map((x) => [x.id, x]));
    const usageById = new Map(rows.map((r) => [r.channel_id, r]));
    const merged = statuses.map((st) => ({ st, r: usageById.get(st.id) }));
    for (const r of rows) if (r.channel_id && !statusById.has(r.channel_id)) merged.push({ st: null, r });
    // 与总览/柱状图统一口径：输入 + 输出 + 缓存读取（Anthropic 的 input 不含缓存读；OpenAI 的 prompt 已含缓存读）
    const tokOf = (r) => (r?.in_tokens || 0) + (r?.out_tokens || 0)
      + (r?.protocol === "openai" ? 0 : (r?.cache_read_tokens || 0));
    const totalTok = merged.reduce((a, x) => a + tokOf(x.r), 0);
    merged.sort((a, b) => tokOf(b.r) - tokOf(a.r) || ((a.st?.priority ?? 9999) - (b.st?.priority ?? 9999)));
    $("channel-stats").innerHTML = merged.length ? `
      <table class="fit-table"><colgroup>
        <col style="width:10%"><col style="width:6%"><col style="width:5%"><col style="width:11%">
        <col style="width:9%"><col style="width:11%"><col style="width:5%"><col style="width:4%">
        <col style="width:6%"><col style="width:5%"><col style="width:6%"><col style="width:5%">
        <col style="width:5%"><col style="width:12%">
      </colgroup><thead><tr>
        <th>通道</th><th>状态</th><th class="num">优先级</th><th>时间段</th>
        <th>统一模型</th><th>上游模型</th><th class="num">请求</th><th class="num">失败</th>
        <th class="num">输入</th><th class="num">输出</th><th class="num">缓存读</th><th class="num">命中率</th><th class="num">耗时</th><th>Token 占比</th>
      </tr></thead><tbody>${merged.map(({ st, r }) => {
        const pct = totalTok > 0 ? (tokOf(r) / totalTok) * 100 : 0;
        const badge = st
          ? `<span class="badge ${st.available_now ? "on" : (st.enabled ? "warn" : "")}">${esc(st.status_text)}</span>`
          : '<span class="tag">历史</span>';
        const windows = st ? formatWindows(st.allowed_windows) : "-";
        return `<tr>
          <td title="${esc(st?.name || r?.channel_name || r?.channel_id || "-")}">${esc(st?.name || r?.channel_name || r?.channel_id || "-")}</td>
          <td>${badge}</td>
          <td class="num">${st ? esc(st.priority) : "-"}</td>
          <td title="${esc(windows)}"><span class="ellipsis">${esc(windows)}</span></td>
          <td><code>${esc(st?.virtual_model || r?.virtual_model || "-")}</code></td>
          <td>${esc(st?.upstream_model || r?.upstream_model || "-")}</td>
          <td class="num">${fmtCompact(r?.requests || 0)}</td>
          <td class="num">${fmtCompact(r?.failures || 0)}</td>
          <td class="num">${fmtCompact(r?.in_tokens || 0)}</td>
          <td class="num">${fmtCompact(r?.out_tokens || 0)}</td>
          <td class="num">${fmtCompact(r?.cache_read_tokens || 0)}</td>
          <td class="num">${Number(r?.cache_hit_rate || 0).toFixed(2)}%</td>
          <td class="num">${fmt(r?.avg_latency_ms || 0)}ms</td>
          <td><div class="bar-wrap"><div class="bar-bg"><div class="bar-fill" style="width:${pct.toFixed(1)}%"></div></div><span class="bar-pct">${pct.toFixed(1)}%</span></div></td>
        </tr>`;
      }).join("")}</tbody></table>` : '<div class="hint">暂无通道。</div>';
    renderUsageChart(lastUsageRows, usageChartMetric);

    const items = logs.items || [];
    $("recent-logs").innerHTML = items.length ? `
      <table class="logs-table fit-table"><colgroup>
        <col style="width:15%"><col style="width:6%"><col style="width:11%"><col style="width:14%">
        <col style="width:22%"><col style="width:13%"><col style="width:7%"><col style="width:6%"><col style="width:6%">
      </colgroup><thead><tr>
        <th>时间</th><th>类型</th><th>本地 Key</th><th>统一模型</th><th>通道 / 上游模型</th>
        <th class="num">in/out</th><th class="num">耗时</th><th>状态</th><th></th>
      </tr></thead>
      <tbody>${items.map((l) => `<tr>
        <td class="nowrap">${esc((l.ts || "").replace("T", " ").slice(5, 19))}</td>
        <td>${l.kind === "test" ? '<span class="tag">测试</span>' : '<span class="tag ok">请求</span>'}</td>
        <td>${esc(l.local_key_name || "-")}</td>
        <td><code>${esc(l.virtual_model)}</code></td>
        <td>${esc(l.channel_name || "-")} / ${esc(l.upstream_model || "-")}</td>
        <td class="num">${fmtCompact(l.in_tokens)} / ${fmtCompact(l.out_tokens)}</td>
        <td class="num">${fmt(l.latency_ms)}ms</td>
        <td><span class="${l.status >= 200 && l.status < 300 ? "st-ok" : "st-err"}">${l.status}</span></td>
        <td><button class="mini" data-log-id="${l.id}">详情</button></td>
      </tr>`).join("")}</tbody></table>` : '<div class="hint">暂无日志。</div>';

    $("logs-pager").innerHTML = `
      <span class="hint">共 ${fmtCompact(logs.total)} 条 · 第 ${logs.page} / ${logs.total_pages} 页</span>
      <span class="pager-btns">
        <select id="logs-page-size">
          ${[10, 20, 50, 100].map((n) => `<option value="${n}" ${n === logsPageSize ? "selected" : ""}>每页 ${n} 条</option>`).join("")}
        </select>
        <button class="mini" id="logs-prev" ${logs.page <= 1 ? "disabled" : ""}>上一页</button>
        <button class="mini" id="logs-next" ${logs.page >= logs.total_pages ? "disabled" : ""}>下一页</button>
      </span>`;
    $("logs-prev").onclick = () => { if (logsPage > 1) { logsPage--; loadStats(); } };
    $("logs-next").onclick = () => { if (logsPage < logs.total_pages) { logsPage++; loadStats(); } };
    $("logs-page-size").onchange = (e) => { logsPageSize = Number(e.target.value) || 20; logsPage = 1; loadStats(); };
    $("recent-logs").querySelectorAll("button[data-log-id]").forEach((btn) => {
      btn.onclick = () => openLogDetail(btn.dataset.logId);
    });
  } catch (err) {
    console.error(err);
  } finally {
    statsLoading = false;
  }
}

async function openLogDetail(id) {
  const dlg = $("log-dialog");
  $("log-detail-meta").innerHTML = '<span class="hint">加载中…</span>';
  $("log-detail-req").textContent = "";
  $("log-detail-resp").textContent = "";
  $("log-detail-error").classList.add("hidden");
  if (!dlg.open) dlg.showModal();
  try {
    const d = await api("/api/stats/logs/" + id);
    $("log-detail-title").textContent = `请求明细 #${d.id}`;
    const ok = d.status >= 200 && d.status < 300;
    $("log-detail-meta").innerHTML = [
      ["时间", (d.ts || "").replace("T", " ").slice(0, 19)],
      ["状态", `<span class="${ok ? "st-ok" : "st-err"}">${d.status}</span>`],
      ["耗时", fmt(d.latency_ms) + " ms"],
      ["统一模型", `<code>${esc(d.virtual_model)}</code>`],
      ["本地 Key", esc(d.local_key_name || "-")],
      ["通道", esc(d.channel_name || "-")],
      ["上游模型", esc(d.upstream_model || "-")],
      ["协议", esc(d.protocol || "-")],
      ["Token", `in ${fmt(d.in_tokens)} / out ${fmt(d.out_tokens)}`],
    ].map(([k, v]) => `<div class="meta-item"><span>${k}</span><b>${v}</b></div>`).join("");
    if (d.error) {
      $("log-detail-error").textContent = "错误：" + d.error;
      $("log-detail-error").classList.remove("hidden");
    }
    $("log-detail-req").textContent = d.request_body ? prettyJson(d.request_body) : "（该条记录未保存请求体，可能是旧版本产生的数据）";
    $("log-detail-resp").textContent = d.response_body ? prettyJson(d.response_body) : "（该条记录未保存响应体，可能是旧版本产生的数据）";
  } catch (err) {
    $("log-detail-meta").innerHTML = `<span class="st-err">加载失败：${esc(err.message || String(err))}</span>`;
  }
}

$("btn-save-retention").onclick = async () => {
  const days = Number($("log-retention").value);
  if (!Number.isInteger(days) || days < 1 || days > 3650) {
    $("retention-msg").textContent = "请输入 1~3650 之间的整数天数";
    return;
  }
  try {
    const r = await api("/api/settings", { method: "PUT", body: JSON.stringify({ log_retention_days: days }) });
    $("log-retention").value = r.log_retention_days;
    $("retention-msg").textContent = `已保存：明细保留 ${r.log_retention_days} 天`;
  } catch (err) {
    $("retention-msg").textContent = "保存失败：" + err.message;
  }
};
$("btn-cleanup-now").onclick = async () => {
  $("retention-msg").textContent = "清理中…";
  try {
    const r = await api("/api/logs/cleanup", { method: "POST", body: "{}" });
    $("retention-msg").textContent = `已清理 ${r.deleted} 条早于 ${r.log_retention_days} 天的明细`;
    await loadStats();
  } catch (err) {
    $("retention-msg").textContent = "清理失败：" + err.message;
  }
};
$("log-detail-close").onclick = () => $("log-dialog").close();
$("copy-req").onclick = () => navigator.clipboard?.writeText($("log-detail-req").textContent);
$("copy-resp").onclick = () => navigator.clipboard?.writeText($("log-detail-resp").textContent);
$("log-dialog").addEventListener("click", (e) => { if (e.target === $("log-dialog")) $("log-dialog").close(); });

init();
