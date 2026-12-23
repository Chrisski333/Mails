//! Rules and blocked senders: which actions a new message of the inbox
//! gets. Only the decision lives here (pure and testable); mail/mod.rs
//! carries the actions out (`run_rules`).
//!
//! A rule is { id, name, enabled, accountId?, match: 'all'|'any',
//! conditions: [{ field, op, value }], actions: [{ type, folder?, tagId? }],
//! stop }. Fields: from, to (to + cc), subject, any, hasAttachments,
//! priority. Operators: contains, notContains, is, startsWith, endsWith.
//! Actions: read, flag, tag, move, delete, junk. A blocked sender
//! ("a@b.c" or "@domain") sends the message straight to the trash.

use serde_json::{Value, json};

fn norm(v: &str) -> String {
    v.trim().to_lowercase()
}

fn addr_text(list: &Value) -> Vec<String> {
    let items: Vec<&Value> = match list {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        v => vec![v],
    };
    items
        .into_iter()
        .map(|a| format!("{} <{}>", a["name"].as_str().unwrap_or_default(), a["address"].as_str().unwrap_or_default()))
        .collect()
}

fn values_of(field: &str, msg: &Value) -> Vec<String> {
    let recipients = || {
        let mut v = addr_text(&msg["to"]);
        v.extend(addr_text(&msg["cc"]));
        v
    };
    let subject = msg["subject"].as_str().unwrap_or_default().to_string();
    match field {
        "from" => addr_text(&msg["from"]),
        "to" => recipients(),
        "subject" => vec![subject],
        "any" => {
            let mut v = addr_text(&msg["from"]);
            v.extend(recipients());
            v.push(subject);
            v
        }
        _ => Vec::new(),
    }
}

fn test(op: &str, text: &str, value: &str) -> bool {
    let t = norm(text);
    let bare = t.rsplit_once('<').and_then(|(_, r)| r.strip_suffix('>')).map_or(t.clone(), str::to_string);
    match op {
        "is" => t == value || bare == value,
        "startsWith" => t.starts_with(value) || bare.starts_with(value),
        "endsWith" => t.ends_with(value) || bare.ends_with(value) || t.trim_end_matches('>').ends_with(value),
        _ => t.contains(value),
    }
}

pub fn condition_matches(cond: &Value, msg: &Value) -> bool {
    let value = norm(cond["value"].as_str().unwrap_or_default());
    match cond["field"].as_str().unwrap_or_default() {
        "hasAttachments" => crate::json::truthy(&msg["hasAttachments"]) == (value != "no"),
        "priority" => msg["priority"].as_str().unwrap_or("normal") == if value.is_empty() { "normal" } else { value.as_str() },
        field => {
            let values = values_of(field, msg);
            let op = cond["op"].as_str().unwrap_or("contains");
            if op == "notContains" {
                return !values.iter().any(|v| norm(v).contains(&value));
            }
            // An empty value would match everything.
            !value.is_empty() && values.iter().any(|v| test(op, v, &value))
        }
    }
}

pub fn rule_matches(rule: &Value, msg: &Value) -> bool {
    let conds = rule["conditions"].as_array().cloned().unwrap_or_default();
    if conds.is_empty() {
        return false;
    }
    if rule["match"] == "any" { conds.iter().any(|c| condition_matches(c, msg)) } else { conds.iter().all(|c| condition_matches(c, msg)) }
}

pub fn is_blocked(blocked: &Value, msg: &Value) -> bool {
    let from_v = if msg["from"].is_array() { &msg["from"][0] } else { &msg["from"] };
    let from = norm(from_v["address"].as_str().unwrap_or_default());
    let Some(at) = from.rfind('@') else { return false };
    let domain = &from[at..];
    blocked.as_array().into_iter().flatten().filter_map(Value::as_str).any(|b| {
        b == from || (b.starts_with('@') && (domain == b || domain.ends_with(&format!(".{}", &b[1..]))))
    })
}

/// Rules that apply to an account (enabled, for all or this account).
pub fn rules_for(rules: &Value, account: &str) -> Vec<Value> {
    rules
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["enabled"] != json!(false) && r["accountId"].as_str().is_none_or(|a| a.is_empty() || a == account))
        .cloned()
        .collect()
}

/// Actions for a message, in order.
pub fn plan(msg: &Value, rules: &Value, blocked: &Value, account: &str) -> Vec<Value> {
    if is_blocked(blocked, msg) {
        return vec![json!({ "type": "delete", "blocked": true })];
    }
    let mut actions = Vec::new();
    for rule in rules_for(rules, account) {
        if !rule_matches(&rule, msg) {
            continue;
        }
        let for_all = rule["accountId"].as_str().is_none_or(str::is_empty);
        for a in rule["actions"].as_array().into_iter().flatten() {
            // Folders belong to one account: a rule for all accounts cannot move.
            if a["type"] == "move" && (for_all || a["folder"].as_str().is_none_or(str::is_empty)) {
                continue;
            }
            actions.push(a.clone());
        }
        if crate::json::truthy(&rule["stop"]) {
            break;
        }
    }
    actions
}

/// The key under which a message counts as checked.
pub fn seen_key(folder: &str, msg: &Value) -> String {
    match msg["messageId"].as_str().filter(|m| !m.is_empty()) {
        Some(m) => format!("m:{m}"),
        None => format!("u:{folder}|{}", match &msg["uid"] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        let msg = json!({ "from": { "name": "Shop", "address": "news@shop.example" }, "to": [], "subject": "Big SALE", "uid": 3 });
        let rules = json!([
            { "enabled": true, "match": "all", "conditions": [{ "field": "subject", "op": "contains", "value": "sale" }],
              "actions": [{ "type": "read" }, { "type": "move", "folder": "Ads" }], "stop": true },
            { "enabled": true, "accountId": "a", "match": "all", "conditions": [{ "field": "from", "op": "endsWith", "value": "@shop.example" }],
              "actions": [{ "type": "move", "folder": "Ads" }] }
        ]);
        // The first rule is for all accounts: its move is dropped; it stops.
        assert_eq!(plan(&msg, &rules, &json!([]), "a"), vec![json!({ "type": "read" })]);
        assert_eq!(plan(&msg, &json!([]), &json!(["@example"]), "a")[0]["blocked"], true);
        assert_eq!(seen_key("INBOX", &msg), "u:INBOX|3");
    }
}
