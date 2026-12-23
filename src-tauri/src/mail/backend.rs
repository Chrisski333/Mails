//! One interface over all kinds of accounts, so that the mail service
//! (mail/mod.rs) treats them alike:
//!
//! | kind  | reached through               | sending              |
//! |-------|-------------------------------|----------------------|
//! | imap  | IMAP (imap.rs)                | SMTP                 |
//! | pop3  | POP3 + local store (local.rs) | SMTP                 |
//! | graph | Microsoft Graph (graph.rs)    | Graph sendMail       |
//! | gmail | Gmail API (gmail.rs)          | Gmail messages/send  |
//! | jmap  | JMAP (jmap.rs)                | EmailSubmission      |
//!
//! A summary of the message lists is { uid, subject, from, to, date, seen,
//! flagged, answered, size, hasAttachments, priority, messageId,
//! inReplyTo, threadId, tags }; `uid` is a number for IMAP and POP3 and a
//! string id for the APIs.

use super::mime::Addr;
use super::{gmail, graph, imap, jmap, local};
use crate::error::ApiResult;
use serde_json::Value;
use tauri::AppHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Imap,
    Pop3,
    Graph,
    Gmail,
    Jmap,
}

impl Kind {
    /// The kind of an account: the API it uses, else its protocol.
    pub fn of(account: &Value) -> Kind {
        match (account["api"].as_str(), account["protocol"].as_str()) {
            (Some("graph"), _) => Kind::Graph,
            (Some("gmail"), _) => Kind::Gmail,
            (_, Some("jmap")) => Kind::Jmap,
            (_, Some("pop3")) => Kind::Pop3,
            _ => Kind::Imap,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Imap => "imap",
            Kind::Pop3 => "pop3",
            Kind::Graph => "graph",
            Kind::Gmail => "gmail",
            Kind::Jmap => "jmap",
        }
    }

    /// Trash folder of the APIs, used when the folder list names none.
    pub fn trash(self) -> Option<&'static str> {
        match self {
            Kind::Graph => Some(graph::TRASH),
            Kind::Gmail => Some(gmail::TRASH),
            _ => None,
        }
    }
}

/// An account with its backend.
pub struct Backend<'a> {
    pub app: &'a AppHandle,
    pub account: &'a Value,
    pub kind: Kind,
}

impl<'a> Backend<'a> {
    pub fn new(app: &'a AppHandle, account: &'a Value) -> Self {
        Self { app, account, kind: Kind::of(account) }
    }

    /// Folders: [{ path, name, role, unseen, depth }].
    pub async fn list_folders(&self) -> ApiResult<Vec<Value>> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::list_folders(app, a).await,
            Kind::Pop3 => local::list_folders(app, a).await,
            Kind::Graph => graph::list_folders(app, a).await,
            Kind::Gmail => gmail::list_folders(app, a).await,
            Kind::Jmap => jmap::list_folders(a).await,
        }
    }

    /// One page of a folder, newest first: { total, messages }.
    pub async fn list_messages(&self, folder: &str, page: u64, query: &str, size: Option<u64>) -> ApiResult<Value> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::list_messages(app, a, folder, page, query, size).await,
            Kind::Pop3 => local::list_messages(app, a, folder, page, query, size).await,
            Kind::Graph => graph::list_messages(app, a, folder, page, query, size).await,
            Kind::Gmail => gmail::list_messages(app, a, folder, page, query, size).await,
            Kind::Jmap => jmap::list_messages(a, folder, page, query, size).await,
        }
    }

    /// The source of a message.
    pub async fn raw_message(&self, folder: &str, uid: &Value) -> ApiResult<Vec<u8>> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::raw_message(app, a, folder, uid).await,
            Kind::Pop3 => local::raw_message(app, a, uid).await,
            Kind::Graph => graph::raw_message(app, a, uid).await,
            Kind::Gmail => gmail::raw_message(app, a, uid).await,
            Kind::Jmap => jmap::raw_message(a, uid).await,
        }
    }

    /// Several sources at once (offline cache); IMAP uses one request on a
    /// separate connection, the others one request per message.
    pub async fn raw_many(&self, folder: &str, uids: &[Value]) -> ApiResult<Vec<(Value, Vec<u8>)>> {
        if self.kind == Kind::Imap {
            let nums: Vec<u32> = uids.iter().filter_map(|u| u.as_u64().map(|n| n as u32)).collect();
            let got = imap::raw_many(self.app, self.account, folder, &nums).await?;
            return Ok(got.into_iter().map(|(u, raw)| (Value::from(u), raw)).collect());
        }
        let mut out = Vec::new();
        for uid in uids {
            match self.raw_message(folder, uid).await {
                Ok(raw) => out.push((uid.clone(), raw)),
                Err(e) if e.code == "NOT_FOUND" => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// flags: { seen?, flagged?, answered?, junk?, mdnSent? }.
    pub async fn set_flags(&self, folder: &str, uid: &Value, flags: &Value) -> ApiResult<()> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::set_flags(app, a, folder, uid, flags).await,
            Kind::Pop3 => local::set_flags(app, a, uid, flags).await,
            Kind::Graph => graph::set_flags(app, a, uid, flags).await,
            Kind::Gmail => gmail::set_flags(app, a, uid, flags).await,
            Kind::Jmap => jmap::set_flags(a, uid, flags).await,
        }
    }

    /// Add / remove tags ({ name, keyword }); returns the tags afterwards.
    pub async fn set_tags(&self, folder: &str, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::set_tags(app, a, folder, uid, add, remove).await,
            Kind::Pop3 => local::set_tags(app, a, uid, add, remove).await,
            Kind::Graph => graph::set_tags(app, a, uid, add, remove).await,
            Kind::Gmail => gmail::set_tags(app, a, uid, add, remove).await,
            Kind::Jmap => jmap::set_tags(a, uid, add, remove).await,
        }
    }

    /// Move; returns the uid in the target folder (null when unknown).
    pub async fn move_message(&self, folder: &str, uid: &Value, target: &str) -> ApiResult<Value> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::move_message(app, a, folder, uid, target).await,
            Kind::Pop3 => local::move_message(app, a, uid, target).await,
            Kind::Graph => graph::move_message(app, a, uid, target).await,
            Kind::Gmail => gmail::move_message(app, a, folder, uid, target).await,
            Kind::Jmap => jmap::move_message(a, uid, target).await,
        }
    }

    /// Delete permanently.
    pub async fn expunge(&self, folder: &str, uid: &Value) -> ApiResult<()> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::expunge(app, a, folder, uid).await,
            Kind::Pop3 => local::expunge(app, a, uid).await,
            Kind::Graph => graph::expunge(app, a, uid).await,
            Kind::Gmail => gmail::expunge(app, a, uid).await,
            Kind::Jmap => jmap::expunge(a, uid).await,
        }
    }

    /// Store a source in a folder; returns its uid (null when unknown).
    pub async fn append(&self, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::append(app, a, folder, raw, flags).await,
            Kind::Pop3 => local::append(app, a, folder, raw, flags).await,
            Kind::Graph => graph::append(app, a, folder, raw, flags).await,
            Kind::Gmail => gmail::append(app, a, folder, raw, flags).await,
            Kind::Jmap => jmap::append(a, folder, raw, flags).await,
        }
    }

    pub async fn find_by_message_id(&self, folder: &str, message_id: &str) -> ApiResult<Value> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::find_by_message_id(app, a, folder, message_id).await,
            Kind::Pop3 => local::find_by_message_id(app, a, folder, message_id).await,
            Kind::Graph => graph::find_by_message_id(app, a, folder, message_id).await,
            Kind::Gmail => gmail::find_by_message_id(app, a, folder, message_id).await,
            Kind::Jmap => jmap::find_by_message_id(a, folder, message_id).await,
        }
    }

    pub async fn create_folder(&self, parent: &str, name: &str) -> ApiResult<String> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::create_folder(app, a, parent, name).await,
            Kind::Pop3 => local::create_folder(app, a, parent, name).await,
            Kind::Graph => graph::create_folder(app, a, parent, name).await,
            Kind::Gmail => gmail::create_folder(app, a, parent, name).await,
            Kind::Jmap => jmap::create_folder(a, parent, name).await,
        }
    }

    pub async fn rename_folder(&self, path: &str, name: &str) -> ApiResult<String> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::rename_folder(app, a, path, name).await,
            Kind::Pop3 => local::rename_folder(app, a, path, name).await,
            Kind::Graph => graph::rename_folder(app, a, path, name).await,
            Kind::Gmail => gmail::rename_folder(app, a, path, name).await,
            Kind::Jmap => jmap::rename_folder(a, path, name).await,
        }
    }

    pub async fn delete_folder(&self, path: &str) -> ApiResult<()> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::delete_folder(app, a, path).await,
            Kind::Pop3 => local::delete_folder(app, a, path).await,
            Kind::Graph => graph::delete_folder(app, a, path).await,
            Kind::Gmail => gmail::delete_folder(app, a, path).await,
            Kind::Jmap => jmap::delete_folder(a, path).await,
        }
    }

    /// Deliver a message. `wire`: what the recipients get (no Bcc);
    /// `copy`: what is filed in `sent_folder` where the server does not
    /// file sent mail itself. `sent_folder` None: no copy (read receipts).
    pub async fn send(&self, from: &Addr, rcpt: &[String], wire: &[u8], copy: &[u8], sent_folder: Option<&str>) -> ApiResult<()> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::send(app, a, &from.address, rcpt, wire, copy, sent_folder).await,
            Kind::Pop3 => {
                super::smtp::send(app, a, &from.address, rcpt, wire).await?;
                if sent_folder.is_some() {
                    local::append(app, a, "Sent", copy, &serde_json::json!({ "seen": true })).await?;
                }
                Ok(())
            }
            // Graph and Gmail take the full source and deliver to all
            // recipients (Bcc included), filing it in "Sent" themselves.
            Kind::Graph => graph::send(app, a, copy).await,
            Kind::Gmail => gmail::send(app, a, copy).await,
            Kind::Jmap => jmap::send(a, from, rcpt, wire, copy, sent_folder).await,
        }
    }

    /// Delete messages older than `days` (0 = all); returns how many.
    pub async fn purge_older(&self, folder: &str, days: i64) -> ApiResult<usize> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::purge_older(app, a, folder, days).await,
            Kind::Pop3 => local::purge_older(app, a, folder, days).await,
            Kind::Graph => graph::purge_older(app, a, folder, days).await,
            Kind::Gmail => gmail::purge_older(app, a, folder, days).await,
            Kind::Jmap => jmap::purge_older(a, folder, days).await,
        }
    }

    /// { used, limit } in bytes, or null.
    pub async fn quota(&self) -> ApiResult<Value> {
        match self.kind {
            Kind::Imap => imap::quota(self.app, self.account).await,
            Kind::Jmap => jmap::quota(self.account).await,
            _ => Ok(Value::Null),
        }
    }

    /// Fails when the account does not work.
    pub async fn test(&self) -> ApiResult<()> {
        let (app, a) = (self.app, self.account);
        match self.kind {
            Kind::Imap => imap::test(app, a).await,
            Kind::Pop3 => local::test(app, a).await,
            Kind::Graph => graph::test(app, a).await,
            Kind::Gmail => gmail::test(app, a).await,
            Kind::Jmap => jmap::test(a).await,
        }
    }

    /// Cheap check for news (APIs only): (new cursor, changed?).
    pub async fn changes(&self, cursor: Option<&str>) -> ApiResult<Option<(String, bool)>> {
        let (app, a) = (self.app, self.account);
        Ok(match self.kind {
            Kind::Graph => Some(graph::changes(app, a, cursor).await?),
            Kind::Gmail => Some(gmail::changes(app, a, cursor).await?),
            Kind::Jmap => Some(jmap::changes(a, cursor).await?),
            _ => None,
        })
    }
}

/// Drop kept connections and session data of an account.
pub async fn close(account_id: &str) {
    imap::close(account_id).await;
    graph::close(account_id);
    gmail::close(account_id);
    jmap::close(account_id);
}
