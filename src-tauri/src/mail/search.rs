//! The search language of the search field, shared by all backends:
//!
//!   from:anna  to:bob  subject:"annual report"  body:invoice
//!   has:attachment  is:unread|read|flagged|unflagged|answered|unanswered
//!   after:2026-01-31  before:31.12.2026  after:2w (also d, m, y)
//!   larger:2M  smaller:500K   and free words (all must match)
//!
//! The window has its own copy for the advanced-search dialog
//! (ui/shared/search-query.js); both must read a query the same way.
//! This module turns a query into what each server understands (IMAP
//! SEARCH, Gmail's query, a JMAP filter, Microsoft Graph's $search /
//! $filter) and checks summaries itself (POP3, cache).

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use serde_json::{Value, json};

const MAX_TERMS: usize = 16;
const MAX_TERM: usize = 200;

/// A parsed query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub text: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub body: Vec<String>,
    pub attachment: bool,
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    /// "YYYY-MM-DD" (local days) or "".
    pub after: String,
    pub before: String,
    pub larger: u64,
    pub smaller: u64,
}

fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// A date as typed: 2026-01-31, 31.1.2026, 31.1.26 or relative 3d/2w/1m/1y.
pub fn parse_date(value: &str, today: NaiveDate) -> String {
    let v = value.trim();
    let nums = |s: &str, sep: char| -> Option<Vec<i64>> { s.split(sep).map(|p| p.parse().ok()).collect() };
    let (y, m, d) = if let Some(p) = nums(&v.replace('/', "-"), '-').filter(|p| p.len() == 3 && v.len() >= 8) {
        (p[0], p[1], p[2])
    } else if let Some(p) = nums(v, '.').filter(|p| p.len() == 3) {
        let y = if p[2] < 100 { p[2] + 2000 } else { p[2] };
        (y, p[1], p[0])
    } else if v.len() >= 2 && v[..v.len() - 1].chars().all(|c| c.is_ascii_digit()) {
        let n: i64 = v[..v.len() - 1].parse().unwrap_or(0);
        let date = match v.chars().last().map(|c| c.to_ascii_lowercase()) {
            Some('d') => today - chrono::Days::new(n as u64),
            Some('w') => today - chrono::Days::new(7 * n as u64),
            Some('m') => today.checked_sub_months(chrono::Months::new(n as u32)).unwrap_or(today),
            Some('y') => today.with_year(today.year() - n as i32).unwrap_or(today),
            _ => return String::new(),
        };
        return ymd(date);
    } else {
        return String::new();
    };
    NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32).map(ymd).unwrap_or_default()
}

/// A size as typed: 500, 500K, 2M, 1.5G (bytes).
pub fn parse_size(value: &str) -> u64 {
    let v = value.trim().to_lowercase();
    let v = v.strip_suffix('b').unwrap_or(&v);
    let (num, f) = match v.chars().last() {
        Some('k') => (&v[..v.len() - 1], 1024f64),
        Some('m') => (&v[..v.len() - 1], 1024f64.powi(2)),
        Some('g') => (&v[..v.len() - 1], 1024f64.powi(3)),
        _ => (v, 1f64),
    };
    num.trim().replace(',', ".").parse::<f64>().map(|n| (n * f).round() as u64).unwrap_or(0)
}

/// Words of a query: (key, value, raw text).
fn tokens(input: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() && out.len() < 64 {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let mut key = String::new();
        let mut j = i;
        while j < chars.len() && chars[j].is_ascii_alphabetic() {
            j += 1;
        }
        if j < chars.len() && chars[j] == ':' && j > i {
            key = chars[i..j].iter().collect::<String>().to_lowercase();
            i = j + 1;
        }
        let value: String;
        if i < chars.len() && chars[i] == '"' {
            let mut k = i + 1;
            while k < chars.len() && chars[k] != '"' {
                k += 1;
            }
            value = chars[i + 1..k].iter().collect();
            i = (k + 1).min(chars.len());
        } else {
            let mut k = i;
            while k < chars.len() && !chars[k].is_whitespace() {
                k += 1;
            }
            value = chars[i..k].iter().collect();
            i = k;
        }
        let raw: String = chars[start..i].iter().collect();
        out.push((key, value.chars().take(MAX_TERM).collect(), raw));
    }
    out
}

/// Parse what was typed into the search field.
pub fn parse(input: &str) -> Query {
    parse_at(input, Local::now().date_naive())
}

pub fn parse_at(input: &str, today: NaiveDate) -> Query {
    let mut q = Query::default();
    for (key, value, raw) in tokens(input) {
        let v = value.trim().to_string();
        let lv = v.to_lowercase();
        match key.as_str() {
            "from" if !v.is_empty() => q.from.push(v),
            "to" if !v.is_empty() => q.to.push(v),
            "subject" if !v.is_empty() => q.subject.push(v),
            "body" if !v.is_empty() => q.body.push(v),
            "is" if matches!(lv.as_str(), "unread" | "read" | "flagged" | "unflagged" | "answered" | "unanswered" | "starred" | "unstarred") => {
                match lv.as_str() {
                    "unread" => q.seen = Some(false),
                    "read" => q.seen = Some(true),
                    "flagged" | "starred" => q.flagged = Some(true),
                    "unflagged" | "unstarred" => q.flagged = Some(false),
                    "answered" => q.answered = Some(true),
                    _ => q.answered = Some(false),
                }
            }
            "has" if lv == "attachment" || lv == "attachments" => q.attachment = true,
            "after" | "since" if !parse_date(&v, today).is_empty() => q.after = parse_date(&v, today),
            "before" | "until" if !parse_date(&v, today).is_empty() => q.before = parse_date(&v, today),
            "larger" if parse_size(&v) > 0 => q.larger = parse_size(&v),
            "smaller" if parse_size(&v) > 0 => q.smaller = parse_size(&v),
            _ => {
                let text = if key.is_empty() { v } else { raw.replace('"', "") };
                if !text.is_empty() {
                    q.text.push(text);
                }
            }
        }
    }
    for list in [&mut q.text, &mut q.from, &mut q.to, &mut q.subject, &mut q.body] {
        list.truncate(MAX_TERMS);
    }
    q
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
            && !self.has_operators()
    }

    /// Anything besides free words?
    pub fn has_operators(&self) -> bool {
        !(self.from.is_empty()
            && self.to.is_empty()
            && self.subject.is_empty()
            && self.body.is_empty()
            && !self.attachment
            && self.seen.is_none()
            && self.flagged.is_none()
            && self.answered.is_none()
            && self.after.is_empty()
            && self.before.is_empty()
            && self.larger == 0
            && self.smaller == 0)
    }

    /// Does a message summary match? `body`: the message text when known
    /// (otherwise body: terms are not checked).
    pub fn matches(&self, m: &Value, body: Option<&str>) -> bool {
        let addr = |a: &Value| format!("{} {}", a["name"].as_str().unwrap_or_default(), a["address"].as_str().unwrap_or_default());
        let subject = m["subject"].as_str().unwrap_or_default().to_lowercase();
        let from = addr(&m["from"]).to_lowercase();
        let to = m["to"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(m["cc"].as_array().into_iter().flatten())
            .map(addr)
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let body = body.map(str::to_lowercase);
        let all = format!("{subject} {from} {to} {}", body.as_deref().unwrap_or_default());
        let has = |hay: &str, words: &[String]| words.iter().all(|w| hay.contains(&w.to_lowercase()));
        if !has(&all, &self.text) || !has(&from, &self.from) || !has(&to, &self.to) || !has(&subject, &self.subject) {
            return false;
        }
        if let Some(b) = &body {
            if !has(b, &self.body) {
                return false;
            }
        }
        if self.attachment && !crate::json::truthy(&m["hasAttachments"]) {
            return false;
        }
        for (k, v) in [("seen", self.seen), ("flagged", self.flagged), ("answered", self.answered)] {
            if v.is_some_and(|v| crate::json::truthy(&m[k]) != v) {
                return false;
            }
        }
        let date = super::mime::ms_from_iso(m["date"].as_str().unwrap_or_default());
        if !self.after.is_empty() && date < day_start_ms(&self.after) {
            return false;
        }
        if !self.before.is_empty() && date >= day_start_ms(&self.before) {
            return false;
        }
        let size = m["size"].as_u64().unwrap_or(0);
        if self.larger > 0 && size <= self.larger {
            return false;
        }
        if self.smaller > 0 && size >= self.smaller {
            return false;
        }
        true
    }

    /// IMAP SEARCH criteria (RFC 3501), strings as literals-free quoted
    /// strings; non-ASCII needs "CHARSET UTF-8" (see `imap_needs_utf8`).
    pub fn to_imap(&self) -> String {
        let s = |v: &str| format!("\"{}\"", v.replace(['\\', '"'], " "));
        let mut conds: Vec<String> = Vec::new();
        for w in &self.text {
            let w = s(w);
            conds.push(format!("OR OR OR SUBJECT {w} FROM {w} TO {w} BODY {w}"));
        }
        for w in &self.from {
            conds.push(format!("FROM {}", s(w)));
        }
        for w in &self.to {
            conds.push(format!("TO {}", s(w)));
        }
        for w in &self.subject {
            conds.push(format!("SUBJECT {}", s(w)));
        }
        for w in &self.body {
            conds.push(format!("BODY {}", s(w)));
        }
        if self.attachment {
            conds.push("HEADER Content-Type \"multipart/mixed\"".into());
        }
        match self.seen {
            Some(true) => conds.push("SEEN".into()),
            Some(false) => conds.push("UNSEEN".into()),
            None => {}
        }
        match self.flagged {
            Some(true) => conds.push("FLAGGED".into()),
            Some(false) => conds.push("UNFLAGGED".into()),
            None => {}
        }
        match self.answered {
            Some(true) => conds.push("ANSWERED".into()),
            Some(false) => conds.push("UNANSWERED".into()),
            None => {}
        }
        let imap_date = |d: &str| NaiveDate::parse_from_str(d, "%Y-%m-%d").map(|d| d.format("%-d-%b-%Y").to_string()).unwrap_or_default();
        if !self.after.is_empty() {
            conds.push(format!("SINCE {}", imap_date(&self.after)));
        }
        if !self.before.is_empty() {
            conds.push(format!("BEFORE {}", imap_date(&self.before)));
        }
        if self.larger > 0 {
            conds.push(format!("LARGER {}", self.larger));
        }
        if self.smaller > 0 {
            conds.push(format!("SMALLER {}", self.smaller));
        }
        if conds.is_empty() { "ALL".into() } else { conds.join(" ") }
    }

    pub fn imap_needs_utf8(&self) -> bool {
        [&self.text, &self.from, &self.to, &self.subject, &self.body].iter().any(|l| l.iter().any(|w| !w.is_ascii()))
    }

    /// Gmail's search syntax.
    pub fn to_gmail(&self) -> String {
        let mut parts = Vec::new();
        for (k, list) in [("from", &self.from), ("to", &self.to), ("subject", &self.subject)] {
            for v in list {
                parts.push(format!("{k}:({})", quote(v)));
            }
        }
        parts.extend(self.body.iter().map(|v| quote(v)));
        if self.attachment {
            parts.push("has:attachment".into());
        }
        match self.seen {
            Some(false) => parts.push("is:unread".into()),
            Some(true) => parts.push("is:read".into()),
            None => {}
        }
        match self.flagged {
            Some(true) => parts.push("is:starred".into()),
            Some(false) => parts.push("-is:starred".into()),
            None => {}
        }
        if !self.after.is_empty() {
            parts.push(format!("after:{}", self.after.replace('-', "/")));
        }
        if !self.before.is_empty() {
            parts.push(format!("before:{}", self.before.replace('-', "/")));
        }
        if self.larger > 0 {
            parts.push(format!("larger:{}", self.larger));
        }
        if self.smaller > 0 {
            parts.push(format!("smaller:{}", self.smaller));
        }
        parts.extend(self.text.iter().map(|v| quote(v)));
        parts.join(" ")
    }

    /// A JMAP Email/query filter for one mailbox.
    pub fn to_jmap(&self, mailbox_id: &str) -> Value {
        let mut conds = vec![json!({ "inMailbox": mailbox_id })];
        conds.extend(self.text.iter().map(|w| json!({ "text": w })));
        for (k, list) in [("from", &self.from), ("to", &self.to), ("subject", &self.subject), ("body", &self.body)] {
            conds.extend(list.iter().map(|w| json!({ k: w })));
        }
        if self.attachment {
            conds.push(json!({ "hasAttachment": true }));
        }
        for (v, kw) in [(self.seen, "$seen"), (self.flagged, "$flagged"), (self.answered, "$answered")] {
            if let Some(v) = v {
                conds.push(if v { json!({ "hasKeyword": kw }) } else { json!({ "notKeyword": kw }) });
            }
        }
        let utc = |d: &str| super::mime::iso_from_ms(day_start_ms(d)).replace(".000Z", "Z");
        if !self.after.is_empty() {
            conds.push(json!({ "after": utc(&self.after) }));
        }
        if !self.before.is_empty() {
            conds.push(json!({ "before": utc(&self.before) }));
        }
        if self.larger > 0 {
            conds.push(json!({ "minSize": self.larger + 1 }));
        }
        if self.smaller > 0 {
            conds.push(json!({ "maxSize": self.smaller }));
        }
        if conds.len() == 1 { conds.remove(0) } else { json!({ "operator": "AND", "conditions": conds }) }
    }

    /// Microsoft Graph: ($search, $filter, what must be checked afterwards).
    /// Graph cannot combine $search with $filter, so a search with words
    /// uses KQL and leaves flags and sizes to `post`.
    pub fn to_graph(&self) -> (Option<String>, Option<String>, Option<Query>) {
        let kql = |v: &str| v.replace(['"', '\\'], " ").split_whitespace().map(str::to_string).collect::<Vec<_>>();
        let mut words: Vec<String> = self.text.iter().flat_map(|v| kql(v)).collect();
        for (k, list) in [("from", &self.from), ("to", &self.to), ("subject", &self.subject), ("body", &self.body)] {
            for v in list {
                words.extend(kql(v).into_iter().map(|w| format!("{k}:{w}")));
            }
        }
        if !words.is_empty() {
            if self.attachment {
                words.push("hasattachments:true".into());
            }
            if !self.after.is_empty() {
                words.push(format!("received>={}", self.after));
            }
            if !self.before.is_empty() {
                words.push(format!("received<{}", self.before));
            }
            let post = Query { seen: self.seen, flagged: self.flagged, larger: self.larger, smaller: self.smaller, ..Default::default() };
            return (Some(words.join(" ")), None, (!post.is_empty()).then_some(post));
        }
        let iso = |d: &str| super::mime::iso_from_ms(day_start_ms(d));
        let mut f = vec![format!(
            "receivedDateTime ge {}",
            if self.after.is_empty() { "1900-01-01T00:00:00Z".to_string() } else { iso(&self.after) }
        )];
        if !self.before.is_empty() {
            f.push(format!("receivedDateTime lt {}", iso(&self.before)));
        }
        if let Some(seen) = self.seen {
            f.push(format!("isRead eq {seen}"));
        }
        match self.flagged {
            Some(true) => f.push("flag/flagStatus eq 'flagged'".into()),
            Some(false) => f.push("flag/flagStatus ne 'flagged'".into()),
            None => {}
        }
        if self.attachment {
            f.push("hasAttachments eq true".into());
        }
        let post = Query { larger: self.larger, smaller: self.smaller, ..Default::default() };
        (None, Some(f.join(" and ")), (!post.is_empty()).then_some(post))
    }
}

fn quote(v: &str) -> String {
    if v.chars().any(char::is_whitespace) { format!("\"{}\"", v.replace('"', "")) } else { v.replace('"', "") }
}

/// Start of a local day in milliseconds.
pub fn day_start_ms(d: &str) -> i64 {
    NaiveDate::parse_from_str(d, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|dt| Local.from_local_datetime(&dt).earliest())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_operators() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let q = parse_at("from:anna subject:\"annual report\" is:unread has:attachment after:1w larger:2M hello x:y", today);
        assert_eq!(q.from, vec!["anna"]);
        assert_eq!(q.subject, vec!["annual report"]);
        assert_eq!(q.seen, Some(false));
        assert!(q.attachment);
        assert_eq!(q.after, "2026-12-14");
        assert_eq!(q.larger, 2 * 1024 * 1024);
        assert_eq!(q.text, vec!["hello", "x:y"]);
        assert_eq!(parse_date("31.12.26", today), "2026-12-31");
        assert_eq!(parse_date("2026-02-30", today), "");
        let m = json!({ "subject": "The Annual Report", "from": { "name": "Anna", "address": "a@x.org" }, "seen": false,
            "hasAttachments": true, "date": "2026-12-20T10:00:00.000Z", "size": 3_000_000, "to": [] });
        let q2 = parse_at("from:anna subject:\"annual report\" is:unread has:attachment after:1w larger:2M", today);
        assert!(q2.matches(&m, None));
        assert!(q2.to_imap().starts_with("FROM \"anna\" SUBJECT"));
    }
}
