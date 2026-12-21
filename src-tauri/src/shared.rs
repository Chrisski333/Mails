//! Rules shared with the interface.
//!
//! A few pieces of logic exist on both sides: the interface needs them to
//! show and edit a setting, the core to store it safely. The JavaScript
//! originals are in `ui/shared/` (toolbar.js, sendchecks.js); the functions
//! here implement the same rules, and the tests at the end check both
//! against the same examples.

use serde_json::{Value, json};
use std::collections::HashSet;

/// Separator entry in a toolbar layout.
pub const SEP: &str = "sep";

/// Every action the reader toolbar can show (ui/shared/toolbar.js ITEMS).
pub const TOOLBAR_IDS: [&str; 16] = [
    "reply", "replyAll", "forward", "flag", "tag", "unread", "snooze", "archive", "spam", "move", "delete", "print",
    "savePdf", "openWindow", "addSender", "block",
];
const DEFAULT_BAR: [&str; 11] = ["reply", "replyAll", "forward", "flag", "tag", "unread", "snooze", "archive", "spam", "move", "delete"];
const DEFAULT_MORE: [&str; 7] = ["print", "savePdf", SEP, "openWindow", SEP, "addSender", "block"];

/// Clean a saved toolbar layout {bar, more, known} like toolbar.js clean():
/// unknown and doubled actions go, at most 50 separators, and actions added
/// by a newer version (not in `known`) are put where the default has them.
pub fn toolbar_clean(raw: &Value) -> Value {
    let default = || json!({ "bar": DEFAULT_BAR, "more": DEFAULT_MORE, "known": TOOLBAR_IDS });
    if !raw.is_object() || (!raw["bar"].is_array() && !raw["more"].is_array()) {
        return default();
    }
    let mut seen = HashSet::new();
    let mut seps = 0;
    let mut list = |v: &Value| -> Vec<String> {
        let mut out = Vec::new();
        for id in v.as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
            if id == SEP {
                seps += 1;
                if seps <= 50 {
                    out.push(id.to_string());
                }
            } else if TOOLBAR_IDS.contains(&id) && seen.insert(id.to_string()) {
                out.push(id.to_string());
            }
        }
        out
    };
    let mut bar = list(&raw["bar"]);
    let mut more = list(&raw["more"]);
    let known: HashSet<&str> = match raw["known"].as_array() {
        Some(k) => k.iter().filter_map(|x| x.as_str()).filter(|x| TOOLBAR_IDS.contains(x)).collect(),
        None => TOOLBAR_IDS.iter().copied().collect(),
    };
    for id in TOOLBAR_IDS {
        if known.contains(id) || seen.contains(id) {
            continue;
        }
        if DEFAULT_BAR.contains(&id) { bar.push(id.into()) } else { more.push(id.into()) }
    }
    json!({ "bar": bar, "more": more, "known": TOOLBAR_IDS })
}

/// Warnings before sending (sendchecks.js settingsOf): all on by default,
/// threshold of recipients 2-500 (default 10).
pub fn send_warnings(raw: &Value) -> Value {
    let n = crate::json::num(&raw["threshold"]).filter(|n| n.is_finite()).map(f64::round);
    let threshold = match n {
        Some(n) if (2.0..=500.0).contains(&n) && !raw["threshold"].is_null() => n as i64,
        _ => 10,
    };
    json!({
        "openRecipients": crate::json::not_false(&raw["openRecipients"]),
        "external": crate::json::not_false(&raw["external"]),
        "replyAll": crate::json::not_false(&raw["replyAll"]),
        "threshold": threshold
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar() {
        assert_eq!(toolbar_clean(&Value::Null)["bar"][0], "reply");
        let t = toolbar_clean(&json!({ "bar": ["delete", "delete", "bogus", "sep"], "more": [], "known": ["delete"] }));
        // Unknown and doubled entries are gone, new actions were added.
        assert_eq!(t["bar"][0], "delete");
        assert_eq!(t["bar"][1], "sep");
        assert!(t["bar"].as_array().unwrap().contains(&json!("reply")));
        assert!(t["more"].as_array().unwrap().contains(&json!("print")));
        let kept = toolbar_clean(&json!({ "bar": ["reply"], "more": [] }));
        assert_eq!(kept["bar"], json!(["reply"]));
    }

    #[test]
    fn warnings() {
        assert_eq!(send_warnings(&Value::Null)["threshold"], 10);
        let w = send_warnings(&json!({ "external": false, "threshold": "40" }));
        assert_eq!(w["external"], false);
        assert_eq!(w["threshold"], 40);
        assert_eq!(send_warnings(&json!({ "threshold": 1 }))["threshold"], 10);
    }
}
