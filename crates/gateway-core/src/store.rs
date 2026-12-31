use crate::config::{AuthMode, Channel, Protocol, TimeWindow};
use crate::keys::{generate_admin_token, generate_local_key, hash_key};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalKeyInfo {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub created_at: String,
    /// 明文（保存在本地 SQLite，供随时查看/复制；旧版本创建的 Key 为 null）
    #[serde(default)]
    pub key_plain: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub kind: String, // "request" | "test"
    pub local_key_id: Option<String>,
    pub local_key_name: Option<String>,
    pub virtual_model: String,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub upstream_model: Option<String>,
    pub protocol: Option<String>,
    pub in_tokens: i64,
    pub out_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub latency_ms: i64,
    pub status: i32,
    pub error: Option<String>,
    /// 客户端请求体（格式化 JSON，已截断），用于请求明细查看
    #[serde(default)]
    pub request_body: Option<String>,
    /// 返回给客户端的响应体（JSON 或 SSE 文本，已截断）
    #[serde(default)]
    pub response_body: Option<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).context("open sqlite database")?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn with_conn<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("sqlite mutex poisoned"))?;
        f(&guard)
    }

    fn init_schema(&self) -> Result<()> {
        self.with_conn(|c| {
            c.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS channels (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    virtual_model TEXT NOT NULL,
                    protocol TEXT NOT NULL,
                    base_url TEXT NOT NULL,
                    api_key TEXT NOT NULL DEFAULT '',
                    auth_mode TEXT NOT NULL DEFAULT 'api_key',
                    upstream_model TEXT NOT NULL,
                    timeout_secs INTEGER NOT NULL DEFAULT 120,
                    headers_json TEXT NOT NULL DEFAULT '{}',
                    priority INTEGER NOT NULL DEFAULT 0,
                    windows_json TEXT NOT NULL DEFAULT '[]',
                    enabled INTEGER NOT NULL DEFAULT 1,
                    disable_thinking INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_channels_virtual ON channels(virtual_model);

                CREATE TABLE IF NOT EXISTS local_keys (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    key_hash TEXT NOT NULL UNIQUE,
                    key_plain TEXT,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS usage_logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'request',
                    local_key_id TEXT,
                    local_key_name TEXT,
                    virtual_model TEXT NOT NULL,
                    channel_id TEXT,
                    channel_name TEXT,
                    upstream_model TEXT,
                    protocol TEXT,
                    in_tokens INTEGER NOT NULL DEFAULT 0,
                    out_tokens INTEGER NOT NULL DEFAULT 0,
                    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                    latency_ms INTEGER NOT NULL DEFAULT 0,
                    status INTEGER NOT NULL DEFAULT 0,
                    error TEXT,
                    request_body TEXT,
                    response_body TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_usage_ts ON usage_logs(ts);
                CREATE INDEX IF NOT EXISTS idx_usage_channel ON usage_logs(channel_id, upstream_model);

                CREATE TABLE IF NOT EXISTS settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                "#,
            )?;
            // 兼容已有数据库：补上后加的 auth_mode 列与 local_keys.key_plain 列
            let has_auth_mode: bool = c
                .prepare("PRAGMA table_info(channels)")?
                .query_map([], |r| Ok(r.get::<_, String>(1)?))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .iter()
                .any(|name| name == "auth_mode");
            if !has_auth_mode {
                c.execute_batch("ALTER TABLE channels ADD COLUMN auth_mode TEXT NOT NULL DEFAULT 'api_key';")?;
            }
            let has_key_plain: bool = c
                .prepare("PRAGMA table_info(local_keys)")?
                .query_map([], |r| Ok(r.get::<_, String>(1)?))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .iter()
                .any(|name| name == "key_plain");
            if !has_key_plain {
                c.execute_batch("ALTER TABLE local_keys ADD COLUMN key_plain TEXT;")?;
            }
            let has_disable_thinking: bool = c
                .prepare("PRAGMA table_info(channels)")?
                .query_map([], |r| Ok(r.get::<_, String>(1)?))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .iter()
                .any(|name| name == "disable_thinking");
            if !has_disable_thinking {
                c.execute_batch("ALTER TABLE channels ADD COLUMN disable_thinking INTEGER NOT NULL DEFAULT 0;")?;
            }
            // 兼容已有数据库：补上请求/响应明细列
            let usage_cols: Vec<String> = c
                .prepare("PRAGMA table_info(usage_logs)")?
                .query_map([], |r| Ok(r.get::<_, String>(1)?))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if !usage_cols.iter().any(|n| n == "request_body") {
                c.execute_batch("ALTER TABLE usage_logs ADD COLUMN request_body TEXT;")?;
            }
            if !usage_cols.iter().any(|n| n == "response_body") {
                c.execute_batch("ALTER TABLE usage_logs ADD COLUMN response_body TEXT;")?;
            }
            Ok(())
        })?;
        self.ensure_setting("admin_token", &generate_admin_token())?;
        Ok(())
    }

    pub fn admin_token(&self) -> Result<String> {
        self.get_setting("admin_token")?
            .context("admin_token missing")
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.with_conn(|c| {
            Ok(c.query_row(
                "SELECT value FROM settings WHERE key=?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }

    /// 明细保留天数（settings.log_retention_days），默认 90。
    pub fn log_retention_days(&self) -> Result<i64> {
        let v = self.ensure_setting("log_retention_days", "90")?;
        Ok(v.trim().parse::<i64>().unwrap_or(90).clamp(1, 3650))
    }

    pub fn set_log_retention_days(&self, days: i64) -> Result<i64> {
        let days = days.clamp(1, 3650);
        self.set_setting("log_retention_days", &days.to_string())?;
        Ok(days)
    }

    /// 删除早于 `days` 天前的请求明细，返回删除行数。
    pub fn cleanup_old_logs(&self, days: i64) -> Result<usize> {
        let days = days.clamp(1, 3650);
        let cutoff = (chrono::Local::now() - chrono::Duration::days(days)).to_rfc3339();
        self.with_conn(|c| {
            let n = c.execute(
                "DELETE FROM usage_logs WHERE julianday(ts) < julianday(?1)",
                params![cutoff],
            )?;
            Ok(n)
        })
    }

    pub fn ensure_setting(&self, key: &str, default: &str) -> Result<String> {
        self.with_conn(|c| {
            let existing: Option<String> = c
                .query_row(
                    "SELECT value FROM settings WHERE key=?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(v) = existing {
                return Ok(v);
            }
            c.execute(
                "INSERT INTO settings(key, value) VALUES(?1, ?2)",
                params![key, default],
            )?;
            Ok(default.to_string())
        })
    }

    // ---- Channels ----

    pub fn list_channels(&self) -> Result<Vec<Channel>> {
        self.with_conn(|c| {
            let mut stmt =
                c.prepare("SELECT * FROM channels ORDER BY virtual_model, priority, id")?;
            let rows = stmt.query_map([], channel_from_row)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(Into::into)
        })
    }

    pub fn get_channel(&self, id: &str) -> Result<Option<Channel>> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT * FROM channels WHERE id=?1",
                params![id],
                channel_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn upsert_channel(&self, ch: &Channel) -> Result<()> {
        let headers = serde_json::to_string(&ch.headers)?;
        let windows = serde_json::to_string(&ch.allowed_windows)?;
        for w in &ch.allowed_windows {
            anyhow::ensure!(w.is_valid(), "invalid time window {} - {}", w.start, w.end);
        }
        self.with_conn(|c| {
            c.execute(
                r#"
                INSERT INTO channels(id, name, virtual_model, protocol, base_url, api_key, auth_mode,
                    upstream_model, timeout_secs, headers_json, priority, windows_json, enabled, disable_thinking)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
                ON CONFLICT(id) DO UPDATE SET
                    name=excluded.name, virtual_model=excluded.virtual_model,
                    protocol=excluded.protocol, base_url=excluded.base_url,
                    api_key=excluded.api_key, auth_mode=excluded.auth_mode,
                    upstream_model=excluded.upstream_model,
                    timeout_secs=excluded.timeout_secs, headers_json=excluded.headers_json,
                    priority=excluded.priority, windows_json=excluded.windows_json,
                    enabled=excluded.enabled, disable_thinking=excluded.disable_thinking
                "#,
                params![
                    ch.id, ch.name, ch.virtual_model, ch.protocol.as_str(), ch.base_url,
                    ch.api_key, ch.auth_mode.as_str(), ch.upstream_model, ch.timeout_secs as i64, headers,
                    ch.priority, windows, ch.enabled as i64, ch.disable_thinking as i64
                ],
            )?;
            Ok(())
        })
    }

    pub fn delete_channel(&self, id: &str) -> Result<()> {
        self.with_conn(|c| {
            c.execute("DELETE FROM channels WHERE id=?1", params![id])?;
            Ok(())
        })
    }

    // ---- Local API Keys ----

    pub fn list_keys(&self) -> Result<Vec<LocalKeyInfo>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT id, name, enabled, created_at, key_plain FROM local_keys ORDER BY created_at DESC")?;
            let rows = stmt.query_map([], |r| {
                Ok(LocalKeyInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    enabled: r.get::<_, i64>(2)? != 0,
                    created_at: r.get(3)?,
                    key_plain: r.get(4)?,
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
        })
    }

    /// 创建本地 Key，返回 (id, 明文 Key)。明文同时保存到本地库，供界面随时查看。
    pub fn create_key(&self, name: &str) -> Result<(String, String)> {
        let id = format!("lk-{}", &hex::encode(rand_bytes(8)));
        let raw = generate_local_key();
        let hash = hash_key(&raw);
        let now = chrono::Local::now().to_rfc3339();
        self.with_conn(|c| {
            c.execute(
                "INSERT INTO local_keys(id, name, key_hash, key_plain, enabled, created_at) VALUES(?1,?2,?3,?4,1,?5)",
                params![id, name, hash, raw, now],
            )?;
            Ok(())
        })?;
        Ok((id, raw))
    }

    /// 重命名本地 Key（仅改展示名，不影响明文与哈希）；同步更新历史明细里的 Key 名称。
    pub fn rename_key(&self, id: &str, name: &str) -> Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "key name cannot be empty");
        anyhow::ensure!(
            name.chars().count() <= 64,
            "key name too long (max 64 chars)"
        );
        self.with_conn(|c| {
            let n = c.execute(
                "UPDATE local_keys SET name=?2 WHERE id=?1",
                params![id, name],
            )?;
            anyhow::ensure!(n == 1, "local key not found: {}", id);
            c.execute(
                "UPDATE usage_logs SET local_key_name=?2 WHERE local_key_id=?1",
                params![id, name],
            )?;
            Ok(())
        })
    }

    /// 为旧版本创建的 Key（明文为空）补存明文，保持哈希不变、可继续验证。
    pub fn set_key_plain(&self, id: &str, plain: &str) -> Result<()> {
        let hash = hash_key(plain);
        self.with_conn(|c| {
            let n = c.execute(
                "UPDATE local_keys SET key_plain=?2, key_hash=?3 WHERE id=?1",
                params![id, plain, hash],
            )?;
            anyhow::ensure!(n == 1, "local key not found: {}", id);
            Ok(())
        })
    }

    pub fn delete_key(&self, id: &str) -> Result<()> {
        self.with_conn(|c| {
            c.execute("DELETE FROM local_keys WHERE id=?1", params![id])?;
            Ok(())
        })
    }

    pub fn verify_key(&self, raw: &str) -> Result<Option<LocalKeyInfo>> {
        let hash = hash_key(raw);
        self.with_conn(|c| {
            c.query_row(
                "SELECT id, name, enabled, created_at, key_plain FROM local_keys WHERE key_hash=?1 AND enabled=1",
                params![hash],
                |r| {
                    Ok(LocalKeyInfo {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        enabled: r.get::<_, i64>(2)? != 0,
                        created_at: r.get(3)?,
                        key_plain: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    // ---- Usage ----

    pub fn log_usage(&self, u: &UsageRecord) -> Result<()> {
        let ts = chrono::Local::now().to_rfc3339();
        self.with_conn(|c| {
            c.execute(
                r#"
                INSERT INTO usage_logs(ts, kind, local_key_id, local_key_name, virtual_model,
                    channel_id, channel_name, upstream_model, protocol, in_tokens, out_tokens,
                    cache_read_tokens, cache_write_tokens, latency_ms, status, error,
                    request_body, response_body)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
                "#,
                params![
                    ts,
                    u.kind,
                    u.local_key_id,
                    u.local_key_name,
                    u.virtual_model,
                    u.channel_id,
                    u.channel_name,
                    u.upstream_model,
                    u.protocol,
                    u.in_tokens,
                    u.out_tokens,
                    u.cache_read_tokens,
                    u.cache_write_tokens,
                    u.latency_ms,
                    u.status,
                    u.error,
                    u.request_body,
                    u.response_body
                ],
            )?;
            Ok(())
        })
    }
}

fn rand_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn channel_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Channel> {
    let protocol: String = r.get("protocol")?;
    let auth_mode: Option<String> = r.get("auth_mode").ok();
    let headers_json: String = r.get("headers_json")?;
    let windows_json: String = r.get("windows_json")?;
    Ok(Channel {
        id: r.get("id")?,
        name: r.get("name")?,
        virtual_model: r.get("virtual_model")?,
        protocol: if protocol == "anthropic" {
            Protocol::Anthropic
        } else {
            Protocol::OpenAi
        },
        base_url: r.get("base_url")?,
        api_key: r.get("api_key")?,
        auth_mode: if auth_mode.as_deref() == Some("token") {
            AuthMode::Token
        } else {
            AuthMode::ApiKey
        },
        upstream_model: r.get("upstream_model")?,
        timeout_secs: r.get::<_, i64>("timeout_secs")? as u64,
        headers: serde_json::from_str(&headers_json).unwrap_or_default(),
        priority: r.get("priority")?,
        allowed_windows: serde_json::from_str(&windows_json).unwrap_or_default(),
        enabled: r.get::<_, i64>("enabled")? != 0,
        disable_thinking: r
            .get::<_, Option<i64>>("disable_thinking")
            .ok()
            .flatten()
            .unwrap_or(0)
            != 0,
    })
}

pub fn empty_windows() -> Vec<TimeWindow> {
    Vec::<TimeWindow>::new()
}

pub fn empty_headers() -> HashMap<String, String> {
    HashMap::<String, String>::new()
}
