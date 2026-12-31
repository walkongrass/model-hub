use crate::config::TimeWindow;
use chrono::{DateTime, Datelike, Local, Timelike};

fn parse_hhmm(s: &str) -> Option<u32> {
    let mut parts = s.trim().split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

impl TimeWindow {
    /// 校验时间段格式是否合法。
    pub fn is_valid(&self) -> bool {
        parse_hhmm(&self.start).is_some()
            && parse_hhmm(&self.end).is_some()
            && self.days.iter().all(|d| *d <= 6)
    }

    /// 判断给定本地时间是否落在该时间窗内，支持跨午夜（如 22:00-02:00）。
    pub fn matches(&self, now: &DateTime<Local>) -> bool {
        let (Some(start), Some(end)) = (parse_hhmm(&self.start), parse_hhmm(&self.end)) else {
            return false;
        };
        if !self.days.is_empty() {
            // chrono weekday(): Mon=0..Sun=6 -> 转成 Sun=0..Sat=6
            let dow = ((now.weekday().num_days_from_monday() + 1) % 7) as u8;
            if !self.days.contains(&dow) {
                return false;
            }
        }
        let minute = now.hour() * 60 + now.minute();
        if start <= end {
            minute >= start && minute < end
        } else {
            // 跨午夜区间：start <= 23:59 或 minute < end
            minute >= start || minute < end
        }
    }
}

/// 过滤出当前时刻可用的通道，并按 priority 升序（同优先级按 id 稳定）排序。
pub fn select_available<'a>(
    channels: &'a [crate::config::Channel],
    virtual_model: &str,
    now: &DateTime<Local>,
) -> Vec<&'a crate::config::Channel> {
    let mut list: Vec<&crate::config::Channel> = channels
        .iter()
        .filter(|c| c.enabled && c.virtual_model == virtual_model)
        .filter(|c| {
            c.allowed_windows.is_empty() || c.allowed_windows.iter().any(|w| w.matches(now))
        })
        .collect();
    list.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).single().unwrap()
    }

    #[test]
    fn normal_window() {
        let w = TimeWindow {
            start: "09:00".into(),
            end: "18:00".into(),
            days: vec![],
        };
        assert!(w.is_valid());
        assert!(w.matches(&at(2026, 12, 30, 9, 0)));
        assert!(w.matches(&at(2026, 12, 30, 17, 59)));
        assert!(!w.matches(&at(2026, 12, 30, 18, 0)));
        assert!(!w.matches(&at(2026, 12, 30, 8, 59)));
    }

    #[test]
    fn overnight_window() {
        let w = TimeWindow {
            start: "22:00".into(),
            end: "02:00".into(),
            days: vec![],
        };
        assert!(w.matches(&at(2026, 12, 30, 23, 30)));
        assert!(w.matches(&at(2026, 12, 31, 1, 30)));
        assert!(!w.matches(&at(2026, 12, 31, 2, 0)));
        assert!(!w.matches(&at(2026, 12, 30, 21, 59)));
    }

    #[test]
    fn weekday_filter() {
        // 2026-12-30 是周三 = 3
        let w = TimeWindow {
            start: "00:00".into(),
            end: "23:59".into(),
            days: vec![3],
        };
        assert!(w.matches(&at(2026, 12, 30, 10, 0)));
        assert!(!w.matches(&at(2026, 12, 31, 10, 0)));
    }
}
