use crate::store::Store;
use anyhow::Result;
use chrono::{Duration, Local};
use rusqlite::params;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub total_requests: i64,
    pub success_requests: i64,
    pub failed_requests: i64,
    pub total_in_tokens: i64,
    pub total_out_tokens: i64,
    pub total_cache_read_tokens: i64,
    pub total_cache_write_tokens: i64,
    /// 缓存命中率（百分比 0-100）。Anthropic 的 input_tokens 不含缓存读，分母补上缓存读/写；
    /// OpenAI 的 prompt_tokens 已含 cached，分母直接用 in_tokens。
    pub cache_hit_rate: f64,
    pub avg_latency_ms: i64,
    pub days: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelStat {
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub virtual_model: String,
    pub upstream_model: Option<String>,
    pub protocol: Option<String>,
    pub requests: i64,
    pub failures: i64,
    pub in_tokens: i64,
    pub out_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    /// 缓存命中率（百分比 0-100），口径同 Summary
    pub cache_hit_rate: f64,
    pub avg_latency_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageLogRow {
    pub id: i64,
    pub ts: String,
    pub kind: String,
    pub local_key_name: Option<String>,
    pub virtual_model: String,
    pub channel_name: Option<String>,
    pub upstream_model: Option<String>,
    pub in_tokens: i64,
    pub out_tokens: i64,
    pub protocol: Option<String>,
    pub latency_ms: i64,
    pub status: i32,
    pub error: Option<String>,
}

/// 请求明细详情：在列表行基础上附带请求体 / 响应体
#[derive(Debug, Clone, Serialize)]
pub struct UsageLogDetail {
    #[serde(flatten)]
    pub row: UsageLogRow,
    pub request_body: Option<String>,
    pub response_body: Option<String>,
}

/// 按日期 × 统一模型分组的用量（用于柱状图）
#[derive(Debug, Clone, Serialize)]
pub struct DailyModelStat {
    pub date: String,
    pub virtual_model: String,
    pub requests: i64,
    pub in_tokens: i64,
    pub out_tokens: i64,
    pub cache_read_tokens: i64,
    /// 总用量（输入 + 输出 + 缓存读取），与看板口径一致
    pub tokens: i64,
}

/// 通道当前实时可用状态（用于统计页展示）
#[derive(Debug, Clone, Serialize)]
pub struct ChannelStatus {
    pub id: String,
    pub name: String,
    pub virtual_model: String,
    pub upstream_model: String,
    pub protocol: String,
    pub base_url: String,
    pub enabled: bool,
    pub priority: i32,
    pub allowed_windows: Vec<crate::config::TimeWindow>,
    pub disable_thinking: bool,
    pub available_now: bool,
    pub status_text: String,
}

/// 分页结果
#[derive(Debug, Clone, Serialize)]
pub struct PagedLogs {
    pub items: Vec<UsageLogRow>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub total_pages: i64,
}

fn cutoff(days: i64) -> String {
    (Local::now() - Duration::days(days.clamp(1, 3650))).to_rfc3339()
}

pub fn summary(store: &Store, days: i64) -> Result<Summary> {
    let since = cutoff(days);
    store.with_conn(|c| {
        let row = c.query_row(
            r#"
            SELECT COUNT(*),
                   SUM(CASE WHEN status >= 200 AND status < 300 THEN 1 ELSE 0 END),
                   SUM(CASE WHEN status < 200 OR status >= 300 THEN 1 ELSE 0 END),
                   COALESCE(SUM(in_tokens), 0), COALESCE(SUM(out_tokens), 0),
                   COALESCE(SUM(cache_read_tokens), 0), COALESCE(SUM(cache_write_tokens), 0),
                   COALESCE(AVG(latency_ms), 0),
                   COALESCE(SUM(cache_read_tokens) * 100.0 / NULLIF(SUM(
                       CASE WHEN protocol='anthropic'
                            THEN in_tokens + cache_read_tokens + cache_write_tokens
                            ELSE in_tokens END), 0), 0)
            FROM usage_logs WHERE kind='request' AND ts >= ?1
            "#,
            params![since],
            |r| {
                Ok(Summary {
                    total_requests: r.get(0)?,
                    success_requests: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    failed_requests: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    total_in_tokens: r.get(3)?,
                    total_out_tokens: r.get(4)?,
                    total_cache_read_tokens: r.get(5)?,
                    total_cache_write_tokens: r.get(6)?,
                    avg_latency_ms: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0) as i64,
                    cache_hit_rate: (r.get::<_, Option<f64>>(8)?.unwrap_or(0.0) * 100.0).round()
                        / 100.0,
                    days,
                })
            },
        );
        match row {
            Ok(s) => Ok(s),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Summary {
                total_requests: 0,
                success_requests: 0,
                failed_requests: 0,
                total_in_tokens: 0,
                total_out_tokens: 0,
                total_cache_read_tokens: 0,
                total_cache_write_tokens: 0,
                cache_hit_rate: 0.0,
                avg_latency_ms: 0,
                days,
            }),
            Err(e) => Err(e.into()),
        }
    })
}

pub fn by_channel(store: &Store, days: i64) -> Result<Vec<ChannelStat>> {
    let since = cutoff(days);
    store.with_conn(|c| {
        let mut stmt = c.prepare(
            r#"
            SELECT channel_id, channel_name, virtual_model, upstream_model, protocol,
                   COUNT(*) AS requests,
                   SUM(CASE WHEN status < 200 OR status >= 300 THEN 1 ELSE 0 END) AS failures,
                   COALESCE(SUM(in_tokens), 0), COALESCE(SUM(out_tokens), 0),
                   COALESCE(SUM(cache_read_tokens), 0), COALESCE(SUM(cache_write_tokens), 0),
                   COALESCE(AVG(latency_ms), 0),
                   COALESCE(SUM(cache_read_tokens) * 100.0 / NULLIF(SUM(
                       CASE WHEN protocol='anthropic'
                            THEN in_tokens + cache_read_tokens + cache_write_tokens
                            ELSE in_tokens END), 0), 0)
            FROM usage_logs
            WHERE kind='request' AND ts >= ?1
            GROUP BY channel_id, channel_name, virtual_model, upstream_model, protocol
            ORDER BY (COALESCE(SUM(in_tokens),0) + COALESCE(SUM(out_tokens),0)) DESC
            "#,
        )?;
        let rows = stmt.query_map(params![since], |r| {
            Ok(ChannelStat {
                channel_id: r.get(0)?,
                channel_name: r.get(1)?,
                virtual_model: r.get(2)?,
                upstream_model: r.get(3)?,
                protocol: r.get(4)?,
                requests: r.get(5)?,
                failures: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                in_tokens: r.get(7)?,
                out_tokens: r.get(8)?,
                cache_read_tokens: r.get(9)?,
                cache_write_tokens: r.get(10)?,
                avg_latency_ms: r.get::<_, f64>(11)? as i64,
                cache_hit_rate: (r.get::<_, Option<f64>>(12)?.unwrap_or(0.0) * 100.0).round()
                    / 100.0,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    })
}

const LOG_COLS: &str =
    "id, ts, kind, local_key_name, virtual_model, channel_name, upstream_model, \
     protocol, in_tokens, out_tokens, latency_ms, status, error";

fn log_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UsageLogRow> {
    Ok(UsageLogRow {
        id: r.get(0)?,
        ts: r.get(1)?,
        kind: r.get(2)?,
        local_key_name: r.get(3)?,
        virtual_model: r.get(4)?,
        channel_name: r.get(5)?,
        upstream_model: r.get(6)?,
        protocol: r.get(7)?,
        in_tokens: r.get(8)?,
        out_tokens: r.get(9)?,
        latency_ms: r.get(10)?,
        status: r.get(11)?,
        error: r.get(12)?,
    })
}

/// 分页查询请求明细，按时间倒序（id 倒序）。page 从 1 开始。
pub fn logs_page(store: &Store, page: i64, page_size: i64) -> Result<PagedLogs> {
    let page_size = page_size.clamp(1, 200);
    let total: i64 = store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM usage_logs", [], |r| r.get(0))?))?;
    let total_pages = ((total + page_size - 1) / page_size).max(1);
    let page = page.clamp(1, total_pages);
    let offset = (page - 1) * page_size;
    let items = store.with_conn(|c| {
        let sql = format!("SELECT {LOG_COLS} FROM usage_logs ORDER BY id DESC LIMIT ?1 OFFSET ?2");
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt
            .query_map(params![page_size, offset], |r| log_row(r))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    Ok(PagedLogs {
        items,
        total,
        page,
        page_size,
        total_pages,
    })
}

/// 单条请求明细（含请求/响应体）
pub fn log_detail(store: &Store, id: i64) -> Result<Option<UsageLogDetail>> {
    use rusqlite::OptionalExtension;
    store.with_conn(|c| {
        let sql =
            format!("SELECT {LOG_COLS}, request_body, response_body FROM usage_logs WHERE id=?1");
        let row = c
            .query_row(&sql, params![id], |r| {
                Ok(UsageLogDetail {
                    row: log_row(r)?,
                    request_body: r.get(13)?,
                    response_body: r.get(14)?,
                })
            })
            .optional()?;
        Ok(row)
    })
}

pub fn recent_logs(store: &Store, limit: i64) -> Result<Vec<UsageLogRow>> {
    store.with_conn(|c| {
        let sql = format!("SELECT {LOG_COLS} FROM usage_logs ORDER BY id DESC LIMIT ?1");
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt
            .query_map(params![limit.clamp(1, 1000)], |r| log_row(r))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

/// 按日期（本地时区）× 统一模型聚合用量，用于按日期堆叠柱状图。
pub fn by_day(store: &Store, days: i64) -> Result<Vec<DailyModelStat>> {
    by_time(store, days, "day")
}

/// 按天或按小时（本地时区）× 统一模型聚合用量。
/// `date` 在天粒度下为 `YYYY-MM-DD`，小时粒度下为 `YYYY-MM-DD HH:00`。
pub fn by_time(store: &Store, days: i64, granularity: &str) -> Result<Vec<DailyModelStat>> {
    let since = cutoff(days);
    let bucket_expr = if granularity == "hour" {
        "substr(ts, 1, 10) || ' ' || substr(ts, 12, 2) || ':00'"
    } else {
        "substr(ts, 1, 10)"
    };
    let sql = format!(
        r#"
        SELECT {bucket_expr} AS bucket, virtual_model,
               COUNT(*),
               COALESCE(SUM(in_tokens), 0),
               COALESCE(SUM(out_tokens), 0),
               COALESCE(SUM(cache_read_tokens), 0),
               -- Anthropic 的 input 不含缓存读；OpenAI 的 prompt 已含 cached_tokens，避免重复计入
               COALESCE(SUM(in_tokens + out_tokens + CASE WHEN protocol='anthropic'
                   THEN cache_read_tokens ELSE 0 END), 0)
        FROM usage_logs
        WHERE kind='request' AND ts >= ?1
        GROUP BY bucket, virtual_model
        ORDER BY bucket ASC, virtual_model ASC
        "#
    );
    store.with_conn(|c| {
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(params![since], |r| {
            Ok(DailyModelStat {
                date: r.get(0)?,
                virtual_model: r.get(1)?,
                requests: r.get(2)?,
                in_tokens: r.get(3)?,
                out_tokens: r.get(4)?,
                cache_read_tokens: r.get(5)?,
                tokens: r.get(6)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    })
}

/// 列出所有通道的当前实时可用状态（启用中 + 当前时间落在允许时间窗内）。
pub fn channels_status(store: &Store) -> Result<Vec<ChannelStatus>> {
    let channels = store.list_channels()?;
    let now = Local::now();
    Ok(channels
        .into_iter()
        .map(|c| {
            let in_window =
                c.allowed_windows.is_empty() || c.allowed_windows.iter().any(|w| w.matches(&now));
            let available_now = c.enabled && in_window;
            let status_text = if !c.enabled {
                "已停用".to_string()
            } else if !in_window {
                "时间窗外".to_string()
            } else {
                "可用".to_string()
            };
            ChannelStatus {
                id: c.id,
                name: c.name,
                virtual_model: c.virtual_model,
                upstream_model: c.upstream_model,
                protocol: c.protocol.as_str().to_string(),
                base_url: c.base_url,
                enabled: c.enabled,
                priority: c.priority,
                allowed_windows: c.allowed_windows,
                disable_thinking: c.disable_thinking,
                available_now,
                status_text,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn by_time_groups_into_hourly_buckets() {
        let path = std::env::temp_dir().join(format!(
            "model-hub-stats-test-{}-{}.db",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).unwrap();
        let now = Local::now();
        let rows = [
            ((now - Duration::minutes(10)).to_rfc3339(), 10),
            ((now - Duration::minutes(5)).to_rfc3339(), 20),
            ((now - Duration::hours(2)).to_rfc3339(), 30),
        ];
        store.with_conn(|c| {
            for (ts, tokens) in rows {
                c.execute(
                    "INSERT INTO usage_logs(ts, kind, virtual_model, protocol, in_tokens, out_tokens, status) \
                     VALUES(?1, 'request', 'coder', 'openai', ?2, 0, 200)",
                    params![ts, tokens],
                )?;
            }
            Ok(())
        }).unwrap();

        let hourly = by_time(&store, 1, "hour").unwrap();
        assert_eq!(hourly.len(), 2);
        assert_eq!(hourly[0].requests, 1);
        assert_eq!(hourly[1].requests, 2);
        assert_eq!(hourly[1].tokens, 30);
        assert!(hourly[0].date.ends_with(":00"));
        assert!(hourly[1].date.ends_with(":00"));

        let _ = std::fs::remove_file(path);
    }
}
