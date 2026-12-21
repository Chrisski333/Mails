//! Known mail providers and their server settings.
//!
//! The account dialog offers these presets; "other provider" entries leave
//! the servers to the user (or to autoconfig.rs). Gmail and Outlook can use
//! the browser sign-in (OAuth 2) or an app password, Microsoft 365 only the
//! browser sign-in, Fastmail an API token (JMAP).

use serde_json::{Value, json};

/// All presets, in the order the account dialog shows them.
pub fn list() -> Value {
    json!({
        "gmail": {
            "label": "Gmail", "protocol": "imap", "auth": ["oauth2", "password"], "oauthProvider": "google",
            "incoming": { "host": "imap.gmail.com", "port": 993, "secure": true },
            "smtp": { "host": "smtp.gmail.com", "port": 465, "secure": true }
        },
        "outlook": {
            "label": "Outlook.com / Hotmail", "protocol": "imap", "auth": ["oauth2", "password"], "oauthProvider": "microsoft",
            "incoming": { "host": "outlook.office365.com", "port": 993, "secure": true },
            "smtp": { "host": "smtp-mail.outlook.com", "port": 587, "secure": false }
        },
        "exchange": {
            "label": "Microsoft Exchange (Microsoft 365)", "protocol": "imap", "auth": ["oauth2"], "oauthProvider": "microsoft",
            "incoming": { "host": "outlook.office365.com", "port": 993, "secure": true },
            "smtp": { "host": "smtp.office365.com", "port": 587, "secure": false }
        },
        "exchangeServer": {
            "label": "Microsoft Exchange Server (on-premises)", "protocol": "imap", "auth": ["password"], "custom": true,
            "incoming": { "host": "", "port": 993, "secure": true },
            "smtp": { "host": "", "port": 587, "secure": false }
        },
        "icloud": {
            "label": "iCloud Mail", "protocol": "imap", "auth": ["password"],
            "incoming": { "host": "imap.mail.me.com", "port": 993, "secure": true },
            "smtp": { "host": "smtp.mail.me.com", "port": 587, "secure": false }
        },
        "imap": {
            "label": "IMAP (other provider)", "protocol": "imap", "auth": ["password"], "custom": true,
            "incoming": { "host": "", "port": 993, "secure": true },
            "smtp": { "host": "", "port": 465, "secure": true }
        },
        "fastmail": {
            "label": "Fastmail (JMAP)", "protocol": "jmap", "auth": ["token"],
            "incoming": { "host": "api.fastmail.com", "port": 443, "secure": true },
            "smtp": { "host": "", "port": 0, "secure": true }
        },
        "jmap": {
            "label": "JMAP (other provider)", "protocol": "jmap", "auth": ["password", "token"], "custom": true,
            "incoming": { "host": "", "port": 443, "secure": true },
            "smtp": { "host": "", "port": 0, "secure": true }
        },
        "pop3": {
            "label": "POP3 (other provider)", "protocol": "pop3", "auth": ["password"], "custom": true,
            "incoming": { "host": "", "port": 995, "secure": true },
            "smtp": { "host": "", "port": 465, "secure": true }
        }
    })
}

/// The preset that fits an address, or null.
pub fn guess(email: &str) -> Value {
    let domain = email.rsplit_once('@').map(|(_, d)| d.to_lowercase()).unwrap_or_default();
    let outlook = ["outlook.", "hotmail.", "live.", "msn."].iter().any(|p| {
        domain.strip_prefix(p).is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c == '.'))
    });
    let id = match domain.as_str() {
        "gmail.com" | "googlemail.com" => "gmail",
        "icloud.com" | "me.com" | "mac.com" => "icloud",
        "fastmail.com" | "fastmail.fm" | "fastmail.de" | "messagingengine.com" => "fastmail",
        _ if outlook => "outlook",
        _ => return Value::Null,
    };
    json!(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses() {
        assert_eq!(guess("a@GMAIL.com"), "gmail");
        assert_eq!(guess("a@outlook.fr"), "outlook");
        assert_eq!(guess("a@hotmail.co.uk"), "outlook");
        assert_eq!(guess("a@example.org"), Value::Null);
        assert_eq!(list()["fastmail"]["protocol"], "jmap");
    }
}
