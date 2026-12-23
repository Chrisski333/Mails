//! Import from Outlook data files (.pst and .ost, Unicode and the old ANSI
//! format), read with Microsoft's `outlook-pst` crate.
//!
//! Outlook keeps a message as a set of MAPI properties, not as its MIME
//! source, so every message is put together again: sender and recipients,
//! subject, date, Message-ID and In-Reply-To, the text and HTML body (or the
//! text of an RTF-only body), attachments and embedded messages, and the
//! useful header fields of the original transport headers. Signed S/MIME
//! messages keep their original signed body, so the signature still checks.
//!
//! The crate's objects are not thread-safe (`Rc`), so everything here runs
//! on one blocking thread; `import` streams the messages to the async side
//! through a channel.

use crate::error::{ApiError, ApiResult};
use crate::mail::mime::Addr;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::raw::Raw;
use mail_builder::headers::text::Text;
use outlook_pst::ltp::prop_context::PropertyValue;
use outlook_pst::ltp::table_context::TableContext;
use outlook_pst::messaging::attachment::{AnsiAttachment, Attachment, AttachmentData, UnicodeAttachment};
use outlook_pst::messaging::folder::Folder;
use outlook_pst::messaging::message::{AnsiMessage, Message, UnicodeMessage};
use outlook_pst::messaging::named_prop::{NamedPropertyGuid, NamedPropertyId};
use outlook_pst::messaging::store::{AnsiStore, EntryId, Store, UnicodeStore};
use outlook_pst::ndb::node_id::NodeId;
use outlook_pst::{AnsiPstFile, UnicodePstFile};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

const PR_FLAG_STATUS: u16 = 0x1090; // 2 = flagged ("follow up"), 1 = completed
const MAX_ATTACHMENT: usize = 100 * 1024 * 1024;
const MAX_DEPTH: usize = 3;

/// Message classes that are not mail (appointments, contacts, tasks, ...).
fn not_mail(class: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^IPM\.(Appointment|Contact|DistList|Task|StickyNote|Activity|Configuration|Microsoft|Outlook\.Recall|Schedule\.Inquiry|Aggregation|AbchPerson|Conversation|Sharing\.Index|ConversationAction|ExtendedRule|Rule|InfoPathForm)").expect("regex")
    });
    RE.is_match(class)
}
fn is_mail_folder(class: &str) -> bool {
    class.is_empty() || class.to_ascii_uppercase().starts_with("IPF.NOTE") || class.to_ascii_uppercase().starts_with("IPF.IMAP")
}
fn is_contact_folder(class: &str) -> bool {
    class.to_ascii_uppercase().starts_with("IPF.CONTACT")
}

/// Folders Outlook keeps for itself.
const SYSTEM_FOLDERS: &[&str] = &[
    "search root", "spam search folder 2", "finder", "common views", "views", "shortcuts", "root - public", "non_ipm_subtree", "reminders",
    "tracked mail processing", "to-do search", "contact search", "eforms registry", "freebusy data", "schedule", "deferred action",
    "conversation action settings", "quick step settings", "yammer root", "recoverable items", "sync issues", "files", "externalcontacts",
];

/* ------------------------------------------------------------------ */
/* Property helpers                                                    */
/* ------------------------------------------------------------------ */

fn text_of(v: Option<&PropertyValue>) -> String {
    match v {
        Some(PropertyValue::Unicode(s)) => s.to_string(),
        Some(PropertyValue::String8(s)) => {
            // ANSI strings: UTF-8 when valid, else Windows-1252.
            let b = s.buffer();
            match std::str::from_utf8(b) {
                Ok(t) => t.to_string(),
                Err(_) => encoding_rs::WINDOWS_1252.decode(b).0.into_owned(),
            }
        }
        Some(PropertyValue::Binary(b)) => String::from_utf8_lossy(b.buffer()).into_owned(),
        _ => String::new(),
    }
    .trim_end_matches('\0')
    .to_string()
}
fn int_of(v: Option<&PropertyValue>) -> Option<i64> {
    match v {
        Some(PropertyValue::Integer16(i)) => Some(*i as i64),
        Some(PropertyValue::Integer32(i)) => Some(*i as i64),
        Some(PropertyValue::Integer64(i)) => Some(*i),
        Some(PropertyValue::Boolean(b)) => Some(*b as i64),
        _ => None,
    }
}
fn bytes_of(v: Option<&PropertyValue>) -> Option<Vec<u8>> {
    match v {
        Some(PropertyValue::Binary(b)) => Some(b.buffer().to_vec()),
        Some(PropertyValue::Unicode(_) | PropertyValue::String8(_)) => Some(text_of(v).into_bytes()),
        _ => None,
    }
}
/// FILETIME → milliseconds since 1970 (None before 1602 or unset).
fn time_of(v: Option<&PropertyValue>) -> Option<i64> {
    match v {
        Some(PropertyValue::Time(t)) if *t > 10_000_000 * 86_400 * 366 => Some(*t / 10_000 - 11_644_473_600_000),
        _ => None,
    }
}

/// The cells of a table row, by property id.
fn row_cells(table: &dyn TableContext, row: &outlook_pst::ltp::table_context::TableRowData) -> HashMap<u16, PropertyValue> {
    let context = table.context();
    let mut out = HashMap::new();
    let Ok(values) = row.columns(context) else { return out };
    for (col, value) in context.columns().iter().zip(values) {
        if let Some(v) = value.and_then(|v| table.read_column(&v, col.prop_type()).ok()) {
            out.insert(col.prop_id(), v);
        }
    }
    out
}

/* ------------------------------------------------------------------ */
/* Opening                                                             */
/* ------------------------------------------------------------------ */

/// An open file: the Unicode or the ANSI flavour (attachments need the
/// concrete types).
pub enum Pst {
    Unicode(Rc<UnicodeStore>),
    Ansi(Rc<AnsiStore>),
}

impl Pst {
    pub fn open(path: &Path) -> ApiResult<Self> {
        let not_pst = |e: std::io::Error| ApiError::new(format!("Not an Outlook data file ({e})"), "NOT_PST");
        if let Ok(file) = UnicodePstFile::open(path) {
            return Ok(Pst::Unicode(UnicodeStore::read(Rc::new(file)).map_err(not_pst)?));
        }
        let file = AnsiPstFile::open(path).map_err(not_pst)?;
        Ok(Pst::Ansi(AnsiStore::read(Rc::new(file)).map_err(not_pst)?))
    }

    fn store(&self) -> Rc<dyn Store> {
        match self {
            Pst::Unicode(s) => s.clone(),
            Pst::Ansi(s) => s.clone(),
        }
    }

    fn entry(&self, row_id: u32) -> std::io::Result<EntryId> {
        self.store().properties().make_entry_id(NodeId::from(row_id))
    }

    /// Open a message with its attachments (file bytes or embedded messages).
    fn message(&self, row_id: u32) -> std::io::Result<(Rc<dyn Message>, Vec<Rc<dyn Attachment>>)> {
        let entry = self.entry(row_id)?;
        macro_rules! open {
            ($store:expr, $msg:ty, $att:ty) => {{
                let m = <$msg>::read($store.clone(), &entry, None)?;
                let mut atts: Vec<Rc<dyn Attachment>> = Vec::new();
                if let Some(table) = m.attachment_table() {
                    for row in table.rows_matrix() {
                        if let Ok(a) = <$att>::read(m.clone(), NodeId::from(u32::from(row.id())), None) {
                            atts.push(a);
                        }
                    }
                }
                Ok((m as Rc<dyn Message>, atts))
            }};
        }
        match self {
            Pst::Unicode(s) => open!(s, UnicodeMessage, UnicodeAttachment),
            Pst::Ansi(s) => open!(s, AnsiMessage, AnsiAttachment),
        }
    }

    fn folder(&self, row_id: u32) -> std::io::Result<Rc<dyn Folder>> {
        self.store().open_folder(&self.entry(row_id)?)
    }

    /// The store's display name.
    pub fn name(&self) -> String {
        self.store().properties().display_name().unwrap_or_default()
    }
}

/// A folder of the file: id, names from the top, class and message count.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u32,
    pub names: Vec<String>,
    pub class: String,
    pub count: u64,
}

/// All folders below the root, depth first, without Outlook's system folders.
pub fn all_folders(pst: &Pst) -> ApiResult<Vec<Entry>> {
    // The root folder (NID_ROOT_FOLDER). Note: Store::root_hierarchy_table()
    // of outlook-pst 1.2 locks the file twice and never returns, so the
    // folder is opened the regular way.
    let root = pst.folder(0x122).map_err(|e| ApiError::new(e.to_string(), "NOT_PST"))?;
    let root = root.hierarchy_table().cloned().ok_or_else(|| ApiError::new("Not an Outlook data file", "NOT_PST"))?;
    let mut out = Vec::new();
    fn walk(pst: &Pst, table: &dyn TableContext, names: &[String], out: &mut Vec<Entry>, depth: usize) {
        if depth > 64 {
            return;
        }
        for row in table.rows_matrix() {
            let id = u32::from(row.id());
            let cells = row_cells(table, row);
            let name = text_of(cells.get(&0x3001));
            if SYSTEM_FOLDERS.contains(&name.trim().to_lowercase().as_str()) {
                continue;
            }
            let Ok(folder) = pst.folder(id) else { continue };
            let props = folder.properties();
            let entry = Entry {
                id,
                names: names.iter().cloned().chain(std::iter::once(if name.is_empty() { "?".into() } else { name })).collect(),
                class: text_of(props.get(0x3613)),
                count: int_of(props.get(0x3602)).unwrap_or(0).max(0) as u64,
            };
            let names = entry.names.clone();
            out.push(entry);
            if let Some(sub) = folder.hierarchy_table() {
                walk(pst, sub.as_ref(), &names, out, depth + 1);
            }
        }
    }
    walk(pst, root.as_ref(), &[], &mut out, 0);
    Ok(out)
}

/// Drop the leading path names every mail folder shares ("Top of Outlook
/// data file", "Personal folders", ...).
pub fn trim_prefix(list: &[Entry]) -> Vec<(Entry, Vec<String>)> {
    let counted: Vec<&Entry> = list.iter().filter(|x| x.count > 0).collect();
    if counted.is_empty() {
        return list.iter().map(|x| (x.clone(), x.names.clone())).collect();
    }
    let mut n = counted.iter().map(|x| x.names.len() - 1).min().unwrap_or(0);
    for i in 0..n {
        if !counted.iter().all(|x| x.names[i] == counted[0].names[i]) {
            n = i;
            break;
        }
    }
    list.iter().map(|x| (x.clone(), x.names[n.min(x.names.len())..].to_vec())).collect()
}

/// What "pst:pick" shows: store name, mail folders with messages (and
/// their parents), and the number of contacts.
pub fn summary(pst: &Pst) -> ApiResult<Value> {
    let all = all_folders(pst)?;
    let mail: Vec<Entry> = all.iter().filter(|x| is_mail_folder(&x.class)).cloned().collect();
    let mut keep = std::collections::HashSet::new();
    for x in mail.iter().filter(|x| x.count > 0) {
        for i in 1..=x.names.len() {
            keep.insert(x.names[..i].join("\0"));
        }
    }
    let listed: Vec<Entry> = mail.into_iter().filter(|x| keep.contains(&x.names.join("\0"))).collect();
    let folders: Vec<Value> =
        trim_prefix(&listed).into_iter().filter(|(_, p)| !p.is_empty()).map(|(x, path)| json!({ "id": x.id.to_string(), "path": path, "count": x.count })).collect();
    let contacts: u64 = all.iter().filter(|x| is_contact_folder(&x.class)).map(|x| x.count).sum();
    Ok(json!({ "name": pst.name(), "folders": folders, "contacts": contacts }))
}

/* ------------------------------------------------------------------ */
/* Messages                                                            */
/* ------------------------------------------------------------------ */

fn smtp(v: &str) -> String {
    let v = v.trim();
    let ok = v.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@'))
        && !v.chars().any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '"'));
    if ok { v.to_string() } else { String::new() }
}

/// A person from a name and candidate addresses (the first SMTP one wins).
fn person(name: &str, candidates: &[String]) -> Option<Addr> {
    let address = candidates.iter().map(|c| smtp(c)).find(|a| !a.is_empty()).unwrap_or_default();
    let n = name.trim();
    if !address.is_empty() {
        return Some(Addr { name: if n != address { n.to_string() } else { String::new() }, address });
    }
    if n.is_empty() {
        return None;
    }
    Some(Addr { name: n.to_string(), address: "unknown@unknown.invalid".into() })
}

fn sender_of(m: &dyn Message) -> Option<Addr> {
    let p = m.properties();
    let g = |id: u16| text_of(p.get(id));
    let if_smtp = |kind: u16, addr: u16| if g(kind).eq_ignore_ascii_case("SMTP") { g(addr) } else { String::new() };
    let name = Some(g(0x0c1a)).filter(|s| !s.is_empty()).unwrap_or_else(|| g(0x0042));
    person(&name, &[if_smtp(0x0c1e, 0x0c1f), g(0x5d01), if_smtp(0x0064, 0x0065), g(0x5d02), g(0x0c1f)])
}

/// To, Cc and Bcc from the recipient table.
fn recipients_of(m: &dyn Message) -> [Vec<Addr>; 3] {
    let mut out: [Vec<Addr>; 3] = Default::default();
    let Some(table) = m.recipient_table() else { return out };
    for row in table.rows_matrix() {
        let c = row_cells(table.as_ref(), row);
        let g = |id: u16| text_of(c.get(&id));
        let addr_type = g(0x3002);
        let p = person(&g(0x3001), &[g(0x39fe), if addr_type.eq_ignore_ascii_case("SMTP") { g(0x3003) } else { String::new() }, g(0x3003)]);
        let Some(p) = p else { continue };
        let kind = match int_of(c.get(&0x0c15)) {
            Some(2) => 1,
            Some(3) => 2,
            _ => 0,
        };
        out[kind].push(p);
    }
    out
}

/// Header fields worth keeping from the original transport headers.
const KEPT_HEADERS: &[&str] = &[
    "references", "reply-to", "list-id", "list-unsubscribe", "list-unsubscribe-post", "list-post", "auto-submitted", "precedence", "x-mailer",
    "user-agent", "organization", "disposition-notification-to",
];

/// Header fields of a header block: (name, raw value with folding).
pub fn header_fields(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.replace("\r\n", "\n").split('\n') {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push_str("\r\n");
                last.1.push_str(line);
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && !k.is_empty()
            && k.bytes().all(|b| (33..=126).contains(&b))
        {
            out.push((k.to_string(), v.trim_start_matches([' ', '\t']).to_string()));
        }
    }
    out
}

fn header_value(fields: &[(String, String)], name: &str) -> String {
    fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

/// The text of an RTF body (for messages that have nothing else).
pub fn rtf_to_text(rtf: &str) -> String {
    if !rtf.starts_with("{\\rtf") {
        return String::new();
    }
    let mut out = String::new();
    let b = rtf.as_bytes();
    let mut i = 0;
    // Groups to skip entirely: destinations ("{\*...}") and tables.
    let mut skip_depth: Option<usize> = None;
    let mut depth = 0usize;
    let mut uc_skip = 0usize;
    while i < b.len() {
        let c = b[i];
        match c {
            b'{' => {
                depth += 1;
                let rest = &rtf[i + 1..];
                if skip_depth.is_none()
                    && (rest.starts_with("\\*")
                        || ["fonttbl", "colortbl", "stylesheet", "info", "pict", "object", "header", "footer"].iter().any(|w| rest.starts_with(&format!("\\{w}"))))
                {
                    skip_depth = Some(depth);
                }
                i += 1;
            }
            b'}' => {
                if skip_depth == Some(depth) {
                    skip_depth = None;
                }
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'\\' => {
                let next = b.get(i + 1).copied().unwrap_or(0);
                if matches!(next, b'{' | b'}' | b'\\') {
                    if skip_depth.is_none() {
                        out.push(next as char);
                    }
                    i += 2;
                } else if next == b'\'' {
                    let hex = rtf.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok());
                    if let (Some(h), None) = (hex, skip_depth) {
                        if uc_skip > 0 {
                            uc_skip -= 1;
                        } else {
                            out.push_str(&encoding_rs::WINDOWS_1252.decode(&[h]).0);
                        }
                    }
                    i += 4;
                } else {
                    let start = i + 1;
                    let mut j = start;
                    while j < b.len() && b[j].is_ascii_alphabetic() {
                        j += 1;
                    }
                    let word = &rtf[start..j];
                    let num_start = j;
                    if j < b.len() && b[j] == b'-' {
                        j += 1;
                    }
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    let num: Option<i32> = rtf[num_start..j].parse().ok();
                    if j < b.len() && b[j] == b' ' {
                        j += 1;
                    }
                    if skip_depth.is_none() {
                        match word {
                            "par" | "line" => out.push('\n'),
                            "tab" => out.push('\t'),
                            "u" => {
                                if let Some(n) = num {
                                    let n = if n < 0 { n + 65536 } else { n } as u32;
                                    out.extend(char::from_u32(n));
                                    uc_skip = 1;
                                }
                            }
                            _ => {}
                        }
                    }
                    i = j.max(i + 2);
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                let ch_len = rtf[i..].chars().next().map_or(1, char::len_utf8);
                if skip_depth.is_none() {
                    if uc_skip > 0 {
                        uc_skip -= 1;
                    } else {
                        out.push_str(&rtf[i..i + ch_len]);
                    }
                }
                i += ch_len;
            }
        }
    }
    let re = regex::Regex::new(r"\n{3,}").expect("regex");
    re.replace_all(&out, "\n\n").trim().to_string()
}

/// A file name usable on every system.
fn file_name(s: &str) -> String {
    let re = regex::Regex::new(r#"[\\/:*?"<>|\r\n]+"#).expect("regex");
    re.replace_all(s, " ").chars().take(120).collect::<String>().trim().to_string()
}

struct Part {
    name: String,
    content_type: String,
    content: Vec<u8>,
    cid: String,
}

fn addresses(list: &[Addr]) -> Address<'static> {
    Address::new_list(list.iter().map(|a| Address::new_address((!a.name.is_empty()).then(|| a.name.clone()), a.address.clone())).collect())
}

/// Rebuild the MIME source of a message.
pub fn message_source(m: &dyn Message, attachments: &[Rc<dyn Attachment>], depth: usize) -> ApiResult<Vec<u8>> {
    let p = m.properties();
    let g = |id: u16| text_of(p.get(id));
    let headers = header_fields(&g(0x007d));
    let [to, cc, bcc] = recipients_of(m);
    let from = sender_of(m);
    let date = time_of(p.get(0x0e06)).or_else(|| time_of(p.get(0x0039))).or_else(|| time_of(p.get(0x3007)));
    let html = match p.get(0x1013) {
        Some(PropertyValue::Binary(b)) => {
            // PR_HTML is bytes in the message's code page; mostly UTF-8.
            let cp = int_of(p.get(0x3fde)).unwrap_or(65001);
            let bytes = b.buffer();
            match (cp, std::str::from_utf8(bytes)) {
                (_, Ok(s)) => s.to_string(),
                (cp, Err(_)) => codepage(cp as u16).decode(bytes).0.into_owned(),
            }
        }
        v => text_of(v),
    };
    let mut text = g(0x1000);
    if html.is_empty() && text.is_empty()
        && let Some(PropertyValue::Binary(rtf)) = p.get(0x1009)
    {
        text = decompress_rtf(rtf.buffer()).map(|r| rtf_to_text(&String::from_utf8_lossy(&r))).unwrap_or_default();
    }
    let mut parts = Vec::new();
    for (i, a) in attachments.iter().enumerate() {
        let ap = a.properties();
        let ag = |id: u16| text_of(ap.get(id));
        let method = int_of(ap.get(0x3705)).unwrap_or(1);
        match a.data() {
            Some(AttachmentData::Message(inner)) if method == 5 => {
                if depth >= MAX_DEPTH {
                    continue;
                }
                let Ok(raw) = message_source(inner.as_ref(), &[], depth + 1) else { continue };
                let subject = text_of(inner.properties().get(0x0037));
                let name = Some(file_name(&subject)).filter(|s| !s.is_empty()).unwrap_or_else(|| "message".into());
                parts.push(Part { name: format!("{name}.eml"), content_type: "message/rfc822".into(), content: raw, cid: String::new() });
            }
            _ if method != 1 && method != 6 => {} // links to files on the old computer
            data => {
                let name = [ag(0x3707), ag(0x3704), ag(0x3001)].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| format!("attachment-{}", i + 1));
                let content = match data {
                    Some(AttachmentData::Binary(b)) if b.buffer().len() <= MAX_ATTACHMENT => Some(b.buffer().to_vec()),
                    None => bytes_of(ap.get(0x3701)).filter(|b| b.len() <= MAX_ATTACHMENT),
                    _ => None,
                };
                let Some(content) = content else {
                    parts.push(Part {
                        name: format!("{name}.txt"),
                        content_type: "text/plain; charset=utf-8".into(),
                        content: format!("The attachment \"{name}\" could not be taken over from the Outlook data file.\n").into_bytes(),
                        cid: String::new(),
                    });
                    continue;
                };
                let cid = ag(0x3712).trim_start_matches('<').trim_end_matches('>').to_string();
                let cid = if !cid.is_empty() && html.contains(&format!("cid:{cid}")) { cid } else { String::new() };
                let content_type = Some(ag(0x370e)).filter(|s| !s.is_empty()).unwrap_or_else(|| crate::mail::compose::mime_for(&name).to_string());
                parts.push(Part { name, content_type, content, cid });
            }
        }
    }
    let message_id = Some(g(0x1035)).filter(|s| !s.is_empty()).unwrap_or_else(|| header_value(&headers, "message-id"));
    let in_reply_to = Some(g(0x1042)).filter(|s| !s.is_empty()).unwrap_or_else(|| header_value(&headers, "in-reply-to"));
    let subject = g(0x0037);
    let angle = |s: &str| s.trim().trim_start_matches('<').trim_end_matches('>').to_string();
    let mut b = MessageBuilder::new().subject(Text::new(subject));
    match &from {
        Some(f) => b = b.from(Address::new_address((!f.name.is_empty()).then(|| f.name.clone()), f.address.clone())),
        None => {
            let raw = header_value(&headers, "from");
            if !raw.is_empty() {
                b = b.header("From", Raw::new(raw));
            }
        }
    }
    if !to.is_empty() {
        b = b.to(addresses(&to));
    }
    if !cc.is_empty() {
        b = b.cc(addresses(&cc));
    }
    if !bcc.is_empty() {
        b = b.bcc(addresses(&bcc));
    }
    if let Some(d) = date {
        b = b.date(mail_builder::headers::date::Date::new(d / 1000));
    }
    if !message_id.is_empty() {
        b = b.message_id(angle(&message_id));
    }
    if !in_reply_to.is_empty() {
        b = b.in_reply_to(angle(&in_reply_to));
    }
    match int_of(p.get(0x0017)) {
        Some(2) => b = b.header("X-Priority", Raw::new("1 (Highest)")).header("Importance", Raw::new("High")),
        Some(0) => b = b.header("X-Priority", Raw::new("5 (Lowest)")).header("Importance", Raw::new("Low")),
        _ => {}
    }
    for (k, v) in &headers {
        if KEPT_HEADERS.contains(&k.to_lowercase().as_str()) {
            b = b.header(k.clone(), Raw::new(v.clone()));
        }
    }
    // Signed S/MIME: the original signed body is the only attachment.
    let class = g(0x001a);
    if class.to_ascii_lowercase().starts_with("ipm.note.smime.multipartsigned") && parts.len() == 1 {
        let body = &parts[0].content;
        let head = String::from_utf8_lossy(&body[..body.len().min(200)]).trim_start().to_ascii_lowercase();
        if head.starts_with("content-type:") || head.starts_with("mime-version:") {
            let envelope = b.text_body("").write_to_vec().map_err(|e| ApiError::msg(e.to_string()))?;
            let top = crate::mail::mime::header_block(&envelope);
            let top = String::from_utf8_lossy(top);
            let mut kept: Vec<&str> = Vec::new();
            for line in top.split("\r\n") {
                if line.starts_with([' ', '\t']) {
                    if let Some(last) = kept.last()
                        && last.is_empty()
                    {
                        continue;
                    }
                    kept.push(line);
                } else if ["content-type:", "content-transfer-encoding:", "mime-version:"].iter().any(|h| line.to_ascii_lowercase().starts_with(h)) {
                    kept.push(""); // marks a dropped field so its folded lines go too
                } else {
                    kept.push(line);
                }
            }
            let mut out = kept.into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\r\n").into_bytes();
            out.extend_from_slice(b"\r\nMIME-Version: 1.0\r\n");
            out.extend_from_slice(body);
            return Ok(out);
        }
    }
    if !html.is_empty() {
        b = b.html_body(html);
        if !text.is_empty() {
            b = b.text_body(text);
        }
    } else {
        b = b.text_body(text);
    }
    for part in parts {
        b = if part.cid.is_empty() { b.attachment(part.content_type, part.name, part.content) } else { b.inline(part.content_type, part.cid, part.content) };
    }
    b.write_to_vec().map_err(|e| ApiError::msg(e.to_string()))
}

/// Encoding of a Windows code page (for PR_HTML in old messages).
fn codepage(cp: u16) -> &'static encoding_rs::Encoding {
    codepage_label(cp).and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes())).unwrap_or(encoding_rs::WINDOWS_1252)
}
fn codepage_label(cp: u16) -> Option<String> {
    Some(match cp {
        65001 => "utf-8".into(),
        932 => "shift_jis".into(),
        936 => "gbk".into(),
        949 => "euc-kr".into(),
        950 => "big5".into(),
        20866 => "koi8-r".into(),
        28591..=28599 => format!("iso-8859-{}", cp - 28590),
        874 | 1250..=1258 => format!("windows-{cp}"),
        _ => return None,
    })
}

/// Decompress PR_RTF_COMPRESSED ([MS-OXRTFCP]).
pub fn decompress_rtf(data: &[u8]) -> Option<Vec<u8>> {
    const PREBUF: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";
    if data.len() < 16 {
        return None;
    }
    let raw_size = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    let magic = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let body = &data[16..];
    if magic == 0x414c_454d {
        // "MELA": stored uncompressed.
        return Some(body[..raw_size.min(body.len())].to_vec());
    }
    if magic != 0x7546_5a4c {
        return None;
    }
    let mut dict = [0u8; 4096];
    dict[..PREBUF.len()].copy_from_slice(PREBUF);
    let mut write = PREBUF.len();
    let mut out = Vec::with_capacity(raw_size.min(64 * 1024 * 1024));
    let mut i = 0;
    'outer: while i < body.len() {
        let control = body[i];
        i += 1;
        for bit in 0..8 {
            if i >= body.len() || out.len() >= raw_size {
                break 'outer;
            }
            if control & (1 << bit) == 0 {
                let c = body[i];
                i += 1;
                out.push(c);
                dict[write % 4096] = c;
                write += 1;
            } else {
                if i + 1 >= body.len() {
                    break 'outer;
                }
                let token = u16::from_be_bytes([body[i], body[i + 1]]);
                i += 2;
                let offset = (token >> 4) as usize;
                let len = (token & 0xf) as usize + 2;
                if offset == write % 4096 {
                    break 'outer; // end marker
                }
                for k in 0..len {
                    let c = dict[(offset + k) % 4096];
                    out.push(c);
                    dict[write % 4096] = c;
                    write += 1;
                }
            }
        }
    }
    Some(out)
}

/// Read, seen, flagged, answered and draft state.
fn flags_of(m: &dyn Message) -> Value {
    let p = m.properties();
    let flags = int_of(p.get(0x0e07)).unwrap_or(1);
    let verb = int_of(p.get(0x1081)).unwrap_or(0);
    json!({
        "seen": flags & 0x01 != 0,
        "flagged": int_of(p.get(PR_FLAG_STATUS)) == Some(2),
        "answered": verb == 102 || verb == 103, // reply, reply to all
        "draft": flags & 0x08 != 0 && flags & 0x04 == 0,
    })
}

/// One message ready to be stored.
pub struct Item {
    pub raw: Vec<u8>,
    pub flags: Value,
    pub message_id: String,
}

/// Every mail of a folder, one at a time: `each` gets `Some(item)` per
/// message or `None` for one that could not be read; it returns false to
/// stop.
pub fn messages(pst: &Pst, folder_id: u32, each: &mut dyn FnMut(Option<Item>) -> bool) -> ApiResult<()> {
    let folder = pst.folder(folder_id).map_err(|e| ApiError::new(e.to_string(), "NOT_FOUND"))?;
    let Some(table) = folder.contents_table() else { return Ok(()) };
    for row in table.rows_matrix() {
        let id = u32::from(row.id());
        let item = (|| -> ApiResult<Option<Item>> {
            let (m, atts) = pst.message(id)?;
            if not_mail(&text_of(m.properties().get(0x001a))) {
                return Ok(None);
            }
            let raw = message_source(m.as_ref(), &atts, 0)?;
            Ok(Some(Item { raw, flags: flags_of(m.as_ref()), message_id: text_of(m.properties().get(0x1035)) }))
        })();
        let go_on = match item {
            Ok(Some(item)) => each(Some(item)),
            Ok(None) => true,
            Err(_) => each(None),
        };
        if !go_on {
            break;
        }
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* Contacts                                                            */
/* ------------------------------------------------------------------ */

/// Property ids of the e-mail addresses of contacts (named properties of
/// PSETID_Address, LIDs 0x8083, 0x8093, 0x80A3).
fn email_props(pst: &Pst) -> Vec<u16> {
    let Ok(map) = pst.store().named_property_map() else { return Vec::new() };
    let props = map.properties();
    let Ok(entries) = props.stream_entry() else { return Vec::new() };
    let mut out = Vec::new();
    for lid in [0x8083u32, 0x8093, 0x80a3] {
        let found = entries.iter().find(|e| {
            e.id() == NamedPropertyId::Number(lid)
                && match e.guid() {
                    g @ NamedPropertyGuid::GuidIndex(_) => props.lookup_guid(g).is_ok_and(|v| v.data1() == 0x0006_2004 && v.data2() == 0 && v.data3() == 0),
                    _ => false,
                }
        });
        if let Some(e) = found {
            out.push(0x8000 + e.prop_id());
        }
    }
    out
}

/// The contacts of all contact folders, in the address book's format.
pub fn contacts(pst: &Pst) -> ApiResult<Vec<Value>> {
    let emails_at = email_props(pst);
    let mut out = Vec::new();
    for f in all_folders(pst)?.into_iter().filter(|f| is_contact_folder(&f.class) && f.count > 0) {
        let Ok(folder) = pst.folder(f.id) else { continue };
        let Some(table) = folder.contents_table() else { continue };
        for row in table.rows_matrix() {
            let Ok((c, _)) = pst.message(u32::from(row.id())) else { continue };
            let p = c.properties();
            if !text_of(p.get(0x001a)).to_ascii_lowercase().starts_with("ipm.contact") {
                continue;
            }
            let g = |id: u16| text_of(p.get(id)).trim().to_string();
            let emails: Vec<Value> = emails_at
                .iter()
                .map(|id| smtp(&g(*id)))
                .filter(|e| !e.is_empty())
                .enumerate()
                .map(|(i, value)| json!({ "type": if i == 0 { "work" } else { "other" }, "value": value }))
                .collect();
            let phones: Vec<Value> = [(0x3a1c, "mobile"), (0x3a08, "work"), (0x3a09, "home"), (0x3a1a, "other"), (0x3a1f, "other")]
                .into_iter()
                .map(|(id, kind)| (kind, g(id)))
                .filter(|(_, v)| !v.is_empty())
                .map(|(kind, value)| json!({ "type": kind, "value": value }))
                .collect();
            let address = |kind: &str, ids: [u16; 5]| {
                let [street, city, region, zip, country] = ids.map(|id| g(id));
                (!street.is_empty() || !city.is_empty() || !zip.is_empty())
                    .then(|| json!({ "type": kind, "street": street, "city": city, "region": region, "zip": zip, "country": country }))
            };
            let addresses: Vec<Value> =
                [address("home", [0x3a5d, 0x3a59, 0x3a5c, 0x3a5b, 0x3a5a]), address("work", [0x3a29, 0x3a27, 0x3a28, 0x3a2a, 0x3a26])].into_iter().flatten().collect();
            let (first, last) = (g(0x3a06), g(0x3a11));
            let name = Some(g(0x3001)).filter(|s| !s.is_empty()).unwrap_or_else(|| [first.as_str(), last.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" "));
            if name.is_empty() && emails.is_empty() {
                continue;
            }
            let birthday = time_of(p.get(0x3a42))
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            out.push(json!({
                "name": name, "first": first, "last": last, "org": g(0x3a16), "title": g(0x3a17),
                "emails": emails, "phones": phones, "addresses": addresses, "birthday": birthday,
                "website": Some(g(0x3a51)).filter(|s| !s.is_empty()).unwrap_or_else(|| g(0x3a50)),
                "notes": g(0x1000).chars().take(10_000).collect::<String>(),
            }));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtf_and_headers() {
        let rtf = r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\*\generator x;}Hallo\par Gr\'fc\'dfe \u8364?\tab x}";
        assert_eq!(rtf_to_text(rtf), "Hallo\nGrüße €\tx");
        let f = header_fields("Subject: a\r\n b\r\nList-Id: <x.y>\r\n");
        assert_eq!(header_value(&f, "subject"), "a b");
        assert_eq!(header_value(&f, "list-id"), "<x.y>");
        assert_eq!(person("A", &["".into(), "a@b.c".into()]).unwrap().address, "a@b.c");
        assert_eq!(person("", &["nope".into()]), None);
        // Uncompressed RTF ("MELA").
        let mut d = vec![0u8; 16];
        d[4..8].copy_from_slice(&3u32.to_le_bytes());
        d[8..12].copy_from_slice(&0x414c_454du32.to_le_bytes());
        d.extend(b"abc");
        assert_eq!(decompress_rtf(&d).unwrap(), b"abc");
    }
}
