//! Export of mail into a new Outlook data file (.pst, Unicode format).
//!
//! The messaging layer of [MS-PST] (section 2.4) needs a fair number of
//! internal nodes besides folders and messages: the message store, the
//! name-to-id map, the root folder, search folders and queues, and table
//! templates whose column sets Outlook expects. Instead of inventing them,
//! the export starts from an empty data file made by Outlook (Empty.pst,
//! published by Microsoft under the MIT license in
//! github.com/microsoft/outlook-pst-rs). All its nodes are copied into the
//! new file; the export then adds its folders under "Top of Outlook data
//! file" (the IPM subtree) and the messages into them, and rebuilds the
//! tables that list them. The node database itself (blocks, B-trees,
//! allocation maps) is written from scratch by ndb.rs.
//!
//! Messages are written as they arrive, so big exports need little memory:
//! only one row per message is kept until `finish` writes the folder tables.
//!
//! Each message keeps its full original header block
//! (PR_TRANSPORT_MESSAGE_HEADERS), its text and HTML body and its
//! attachments; the recipient table lists To, Cc and Bcc.

use super::ltp::{self, Layout, Row, SubnodeIds, Val, pt};
use super::ndb::{self, NdbWriter, SubEntry};
use crate::error::{ApiError, ApiResult};
use crate::mail::mime::Addr;
use std::collections::BTreeMap;
use std::path::Path;

/// The empty Outlook data file (see Empty.pst.LICENSE).
const TEMPLATE: &[u8] = include_bytes!("Empty.pst");

/* Node ids of the template ([MS-PST] 2.4.1). */
const NID_MESSAGE_STORE: u32 = 0x21;
/// "Top of Outlook data file".
pub const NID_IPM_SUBTREE: u32 = 0x8022;
const NID_HIERARCHY_TEMPLATE: u32 = 0x60d;
const NID_CONTENTS_TEMPLATE: u32 = 0x60e;
const NID_ASSOC_TEMPLATE: u32 = 0x60f;
const NID_ATTACHMENT_TABLE: u32 = 0x671;
const NID_RECIPIENT_TABLE: u32 = 0x692;

/* NID types. */
const T_FOLDER: u32 = 0x02;
const T_MESSAGE: u32 = 0x04;
const T_ATTACHMENT: u32 = 0x05;
const T_HIERARCHY: u32 = 0x0d;
const T_CONTENTS: u32 = 0x0e;
const T_ASSOC: u32 = 0x0f;

fn nid_of(index: u32, kind: u32) -> u32 {
    (index << 5) | kind
}

/// Property ids used here ([MS-OXPROPS]).
mod p {
    pub const IMPORTANCE: u16 = 0x0017;
    pub const MESSAGE_CLASS: u16 = 0x001a;
    pub const PRIORITY: u16 = 0x0026;
    pub const SENSITIVITY: u16 = 0x0036;
    pub const SUBJECT: u16 = 0x0037;
    pub const CLIENT_SUBMIT_TIME: u16 = 0x0039;
    pub const SENT_REPRESENTING_NAME: u16 = 0x0042;
    pub const SENT_REPRESENTING_ADDRTYPE: u16 = 0x0064;
    pub const SENT_REPRESENTING_EMAIL: u16 = 0x0065;
    pub const CONVERSATION_TOPIC: u16 = 0x0070;
    pub const TRANSPORT_HEADERS: u16 = 0x007d;
    pub const SENDER_NAME: u16 = 0x0c1a;
    pub const SENDER_ADDRTYPE: u16 = 0x0c1e;
    pub const SENDER_EMAIL: u16 = 0x0c1f;
    pub const RECIPIENT_TYPE: u16 = 0x0c15;
    pub const DISPLAY_BCC: u16 = 0x0e02;
    pub const DISPLAY_CC: u16 = 0x0e03;
    pub const DISPLAY_TO: u16 = 0x0e04;
    pub const DELIVERY_TIME: u16 = 0x0e06;
    pub const MESSAGE_FLAGS: u16 = 0x0e07;
    pub const MESSAGE_SIZE: u16 = 0x0e08;
    pub const MESSAGE_STATUS: u16 = 0x0e17;
    pub const HASATTACH: u16 = 0x0e1b;
    pub const NORMALIZED_SUBJECT: u16 = 0x0e1d;
    pub const RESPONSIBILITY: u16 = 0x0e0f;
    pub const ATTACH_SIZE: u16 = 0x0e20;
    pub const RECORD_KEY: u16 = 0x0ff9;
    pub const OBJECT_TYPE: u16 = 0x0ffe;
    pub const ENTRYID: u16 = 0x0fff;
    pub const BODY: u16 = 0x1000;
    pub const HTML: u16 = 0x1013;
    pub const NATIVE_BODY: u16 = 0x1016;
    pub const MESSAGE_ID: u16 = 0x1035;
    pub const REFERENCES: u16 = 0x1039;
    pub const IN_REPLY_TO: u16 = 0x1042;
    pub const ICON_INDEX: u16 = 0x1080;
    pub const LAST_VERB: u16 = 0x1081;
    pub const FLAG_STATUS: u16 = 0x1090;
    pub const DISPLAY_NAME: u16 = 0x3001;
    pub const ADDRTYPE: u16 = 0x3002;
    pub const EMAIL: u16 = 0x3003;
    pub const CREATION_TIME: u16 = 0x3007;
    pub const LAST_MODIFIED: u16 = 0x3008;
    pub const SEARCH_KEY: u16 = 0x300b;
    pub const CONTENT_COUNT: u16 = 0x3602;
    pub const CONTENT_UNREAD: u16 = 0x3603;
    pub const SUBFOLDERS: u16 = 0x360a;
    pub const CONTAINER_CLASS: u16 = 0x3613;
    pub const ATTACH_DATA: u16 = 0x3701;
    pub const ATTACH_EXTENSION: u16 = 0x3703;
    pub const ATTACH_FILENAME: u16 = 0x3704;
    pub const ATTACH_METHOD: u16 = 0x3705;
    pub const ATTACH_LONG_FILENAME: u16 = 0x3707;
    pub const RENDERING_POSITION: u16 = 0x370b;
    pub const ATTACH_MIME_TAG: u16 = 0x370e;
    pub const ATTACH_CONTENT_ID: u16 = 0x3712;
    pub const ATTACH_FLAGS: u16 = 0x3714;
    pub const DISPLAY_TYPE: u16 = 0x3900;
    pub const DISPLAY_NAME_7BIT: u16 = 0x39ff;
    pub const SEND_RICH_INFO: u16 = 0x3a40;
    pub const INTERNET_CPID: u16 = 0x3fde;
    pub const SENDER_SMTP: u16 = 0x5d01;
    pub const SENT_REPRESENTING_SMTP: u16 = 0x5d02;
    pub const ATTACHMENT_HIDDEN: u16 = 0x7ffe;
}

/// Store entry id properties that hold the store's unique id.
const STORE_UID_PROPS: [u16; 4] = [0x35e0, 0x35e3, 0x35e6, 0x35e7];

/// Milliseconds since 1970 → FILETIME (100 ns since 1601).
pub fn filetime(ms: i64) -> i64 {
    (ms + 11_644_473_600_000) * 10_000
}

/// Subject without reply/forward prefixes (Outlook's "conversation topic").
pub fn normalized_subject(s: &str) -> String {
    let re = regex::Regex::new(r"(?i)^\s*((re|aw|fw|fwd|wg|sv|vs|tr|r|rif|antw|odp|vb|ynt)\s*(\[\d+\])?\s*:\s*)+").expect("regex");
    re.replace(s, "").to_string()
}

/// Names of an address list, as Outlook shows them in "To" / "Cc".
fn display_list(list: &[Addr]) -> String {
    list.iter().map(|a| if a.name.is_empty() { a.address.as_str() } else { a.name.as_str() }).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; ")
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
}

/// One-off entry id of an SMTP recipient ([MS-OXCDATA] 2.2.5.1).
pub fn one_off_entry_id(name: &str, address: &str) -> Vec<u8> {
    let mut out = vec![0u8; 4]; // flags
    out.extend([0x81, 0x2b, 0x1f, 0xa4, 0xbe, 0xa3, 0x10, 0x19, 0x9d, 0x6e, 0x00, 0xdd, 0x01, 0x0f, 0x54, 0x02]);
    // Version 0, flags: MAPI_UNICODE | "send as Outlook decides".
    out.extend([0, 0]);
    out.extend((0x8000u16 | 0x0001).to_le_bytes());
    out.extend(utf16z(if name.is_empty() { address } else { name }));
    out.extend(utf16z("SMTP"));
    out.extend(utf16z(address));
    out
}

/// Search key of an address: "SMTP:ADDRESS" in capitals with a terminating zero.
fn search_key(address: &str) -> Vec<u8> {
    format!("SMTP:{}\0", address.to_uppercase()).into_bytes()
}

/// A file name in 8.3 form for PR_ATTACH_FILENAME.
pub fn short_name(name: &str) -> String {
    let p = Path::new(name);
    let ext: String = p.extension().map(|e| e.to_string_lossy().chars().take(3).collect()).unwrap_or_default();
    let base: String = p.file_stem().map(|s| s.to_string_lossy().chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect()).unwrap_or_default();
    let base = if base.is_empty() { "FILE".to_string() } else { base };
    format!("{}~1{}", base.to_uppercase(), if ext.is_empty() { String::new() } else { format!(".{}", ext.to_uppercase()) })
}

/// The header block of a raw message (8-bit headers as UTF-8 when valid, else Latin-1).
fn header_block(raw: &[u8]) -> String {
    let head = crate::mail::mime::header_block(&raw[..raw.len().min(1024 * 1024)]);
    match std::str::from_utf8(head) {
        Ok(s) => s.to_string(),
        Err(_) => head.iter().map(|&b| b as char).collect(),
    }
}

/// Importance from the header fields: 0 low, 1 normal, 2 high.
fn importance_of(m: &crate::mail::mime::Parsed) -> i64 {
    let get = |k: &str| m.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.trim().to_lowercase()).unwrap_or_default();
    match get("importance").as_str() {
        "high" => return 2,
        "low" => return 0,
        _ => {}
    }
    match get("x-priority").chars().next() {
        Some('1' | '2') => 2,
        Some('4' | '5') => 0,
        _ => 1,
    }
}

fn random16() -> Vec<u8> {
    uuid::Uuid::new_v4().as_bytes().to_vec()
}

struct Folder {
    name: String,
    parent: u32,
    rows: Vec<Row>,
    count: i64,
    unread: i64,
    children: Vec<u32>,
}

pub struct PstExport {
    template: ndb::Pst,
    ndb: NdbWriter,
    store_name: String,
    rgnid: [u32; 32],
    next_folder: u32,
    next_message: u32,
    row_ver: u32,
    hierarchy: Layout,
    contents: Layout,
    assoc: Layout,
    attachments: Layout,
    recipients: Layout,
    folders: BTreeMap<u32, Folder>,
    order: Vec<u32>,
}

impl PstExport {
    pub fn create(file: &Path, store_name: &str) -> ApiResult<Self> {
        let template = ndb::read_pst(TEMPLATE)?;
        let layout = |nid: u32| -> ApiResult<Layout> { ltp::parse_tc(template.nodes.get(&nid).ok_or_else(|| ApiError::msg("Damaged template"))?) };
        let (hierarchy, contents, assoc, attachments, recipients) =
            (layout(NID_HIERARCHY_TEMPLATE)?, layout(NID_CONTENTS_TEMPLATE)?, layout(NID_ASSOC_TEMPLATE)?, layout(NID_ATTACHMENT_TABLE)?, layout(NID_RECIPIENT_TABLE)?);
        let mut rgnid = [0u32; 32];
        for (i, v) in rgnid.iter_mut().enumerate() {
            *v = ndb::rd32(&template.header, 44 + i * 4);
        }
        let mut ndb = NdbWriter::create(file)?;
        ndb.start_ids(ndb::rd64(&template.header, 516), ndb::rd64(&template.header, 32));
        Ok(Self {
            ndb,
            store_name: if store_name.is_empty() { "Mails".into() } else { store_name.into() },
            next_folder: rgnid[T_FOLDER as usize] + 1,
            next_message: rgnid[T_MESSAGE as usize] + 1,
            rgnid,
            row_ver: 0x100,
            hierarchy,
            contents,
            assoc,
            attachments,
            recipients,
            folders: BTreeMap::new(),
            order: Vec::new(),
            template,
        })
    }

    fn ver(&mut self) -> u32 {
        self.row_ver += 1;
        self.row_ver
    }

    /// Add a folder below `parent` (None: the top level); returns its id.
    pub fn add_folder(&mut self, parent: Option<u32>, name: &str) -> u32 {
        let parent_nid = parent.unwrap_or(NID_IPM_SUBTREE);
        let mut siblings: Vec<String> = self.folders.values().filter(|f| f.parent == parent_nid).map(|f| f.name.to_lowercase()).collect();
        if parent_nid == NID_IPM_SUBTREE {
            siblings.push("deleted items".into());
        }
        let base = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("Folder").to_string();
        let mut unique = base.clone();
        let mut n = 2;
        while siblings.contains(&unique.to_lowercase()) {
            unique = format!("{base} ({n})");
            n += 1;
        }
        let nid = nid_of(self.next_folder, T_FOLDER);
        self.next_folder += 1;
        self.folders.insert(nid, Folder { name: unique, parent: parent_nid, rows: Vec::new(), count: 0, unread: 0, children: Vec::new() });
        self.order.push(nid);
        if let Some(pf) = parent.and_then(|p| self.folders.get_mut(&p)) {
            pf.children.push(nid);
        }
        nid
    }

    /// Write a subnode (heap pages) with its own big values; returns its entry.
    fn write_node(&mut self, nid: u32, pages: Vec<Vec<u8>>, big: SubnodeIds) -> ApiResult<SubEntry> {
        let mut own = Vec::new();
        for (vnid, chunks) in big.values {
            let refs: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
            own.push(SubEntry { nid: vnid, bid_data: self.ndb.write_chunks(&refs)?, bid_sub: 0 });
        }
        let refs: Vec<&[u8]> = pages.iter().map(Vec::as_slice).collect();
        Ok(SubEntry { nid, bid_data: self.ndb.write_chunks(&refs)?, bid_sub: self.ndb.write_subnodes(&mut own)? })
    }

    fn write_top(&mut self, nid: u32, parent: u32, pages: Vec<Vec<u8>>, big: SubnodeIds) -> ApiResult<()> {
        let e = self.write_node(nid, pages, big)?;
        self.ndb.add_node(nid, parent, e.bid_data, e.bid_sub);
        Ok(())
    }

    /// Add a message to a folder. `flags`: seen, flagged, answered, draft;
    /// `date_ms`: receive time (0: from the message).
    pub fn add_message(&mut self, folder: u32, raw: &[u8], flags: &serde_json::Value, date_ms: i64) -> ApiResult<()> {
        if !self.folders.contains_key(&folder) {
            return Err(ApiError::msg("Unknown folder"));
        }
        let truthy = |k: &str| crate::json::truthy(&flags[k]);
        let m = crate::mail::mime::parse(raw);
        let nid = nid_of(self.next_message, T_MESSAGE);
        self.next_message += 1;
        let mut big = SubnodeIds::new(1);
        let mut props: Vec<(u16, u16, Val)> = Vec::new();
        let mut prop = |id: u16, t: u16, v: Val| {
            if !matches!(&v, Val::Text(s) if s.is_empty()) {
                props.push((id, t, v));
            }
        };
        let from = m.from.first().cloned().unwrap_or_default();
        let sent = m.date.as_deref().map(crate::mail::mime::ms_from_iso).filter(|t| *t > 0);
        let received = if date_ms > 0 { date_ms } else { sent.unwrap_or_else(crate::json::now_ms) };
        let attachments: Vec<&crate::mail::mime::Attachment> = m.attachments.iter().collect();
        let seen = truthy("seen");
        let msg_flags = (seen as i64) | if truthy("draft") { 0x08 } else { 0 } | if attachments.is_empty() { 0 } else { 0x10 };
        let text = |s: &str| Val::Text(s.to_string());
        let shown = |a: &Addr| if a.name.is_empty() { a.address.clone() } else { a.name.clone() };
        prop(p::MESSAGE_CLASS, pt::UNICODE, text("IPM.Note"));
        prop(p::SUBJECT, pt::UNICODE, text(&m.subject));
        prop(p::CONVERSATION_TOPIC, pt::UNICODE, Val::Text(normalized_subject(&m.subject)));
        prop(p::NORMALIZED_SUBJECT, pt::UNICODE, Val::Text(normalized_subject(&m.subject)));
        prop(p::IMPORTANCE, pt::I4, Val::Int(importance_of(&m)));
        prop(p::PRIORITY, pt::I4, Val::Int(0));
        prop(p::SENSITIVITY, pt::I4, Val::Int(0));
        if let Some(s) = sent {
            prop(p::CLIENT_SUBMIT_TIME, pt::SYSTIME, Val::Int(filetime(s)));
        }
        for id in [p::DELIVERY_TIME, p::CREATION_TIME, p::LAST_MODIFIED] {
            prop(id, pt::SYSTIME, Val::Int(filetime(received)));
        }
        prop(p::SENDER_NAME, pt::UNICODE, Val::Text(shown(&from)));
        prop(p::SENDER_EMAIL, pt::UNICODE, text(&from.address));
        prop(p::SENDER_SMTP, pt::UNICODE, text(&from.address));
        prop(p::SENT_REPRESENTING_NAME, pt::UNICODE, Val::Text(shown(&from)));
        prop(p::SENT_REPRESENTING_EMAIL, pt::UNICODE, text(&from.address));
        prop(p::SENT_REPRESENTING_SMTP, pt::UNICODE, text(&from.address));
        if !from.address.is_empty() {
            prop(p::SENDER_ADDRTYPE, pt::UNICODE, text("SMTP"));
            prop(p::SENT_REPRESENTING_ADDRTYPE, pt::UNICODE, text("SMTP"));
        }
        prop(p::DISPLAY_TO, pt::UNICODE, Val::Text(display_list(&m.to)));
        prop(p::DISPLAY_CC, pt::UNICODE, Val::Text(display_list(&m.cc)));
        prop(p::DISPLAY_BCC, pt::UNICODE, Val::Text(display_list(&m.bcc)));
        prop(p::MESSAGE_FLAGS, pt::I4, Val::Int(msg_flags));
        prop(p::MESSAGE_SIZE, pt::I4, Val::Int(raw.len().min(0x7fff_ffff) as i64));
        prop(p::MESSAGE_STATUS, pt::I4, Val::Int(0));
        prop(p::HASATTACH, pt::BOOLEAN, Val::Bool(!attachments.is_empty()));
        prop(p::SEARCH_KEY, pt::BINARY, Val::Bytes(random16()));
        let bracket = |id: &str| if id.is_empty() || id.starts_with('<') { id.to_string() } else { format!("<{id}>") };
        prop(p::MESSAGE_ID, pt::UNICODE, Val::Text(bracket(&m.message_id)));
        prop(p::IN_REPLY_TO, pt::UNICODE, Val::Text(bracket(&m.in_reply_to)));
        prop(p::REFERENCES, pt::UNICODE, Val::Text(m.references.iter().map(|r| bracket(r)).collect::<Vec<_>>().join(" ")));
        prop(p::TRANSPORT_HEADERS, pt::UNICODE, Val::Text(header_block(raw)));
        prop(p::INTERNET_CPID, pt::I4, Val::Int(65001));
        if truthy("flagged") {
            prop(p::FLAG_STATUS, pt::I4, Val::Int(2));
        }
        if truthy("answered") {
            prop(p::LAST_VERB, pt::I4, Val::Int(102)); // EXCHIVERB_REPLYTOSENDER
            prop(p::ICON_INDEX, pt::I4, Val::Int(0x105)); // "replied" icon
        }
        prop(p::BODY, pt::UNICODE, text(&m.text));
        if !m.html.is_empty() {
            prop(p::HTML, pt::BINARY, Val::Bytes(m.html.as_bytes().to_vec()));
            prop(p::NATIVE_BODY, pt::I4, Val::Int(3)); // HTML
        } else {
            prop(p::NATIVE_BODY, pt::I4, Val::Int(1)); // plain text
        }

        // Subnodes: recipient table, attachment table and attachments, big values.
        let mut subs = Vec::new();
        let recipients: Vec<(&Addr, i64)> =
            m.to.iter().map(|a| (a, 1)).chain(m.cc.iter().map(|a| (a, 2))).chain(m.bcc.iter().map(|a| (a, 3))).filter(|(a, _)| !a.address.is_empty()).collect();
        let mut rows = Vec::new();
        for (i, (a, kind)) in recipients.iter().enumerate() {
            let name = shown(a);
            let cells = BTreeMap::from([
                (p::RECIPIENT_TYPE, Val::Int(*kind)),
                (p::RESPONSIBILITY, Val::Bool(false)),
                (p::RECORD_KEY, Val::Bytes(random16())),
                (p::OBJECT_TYPE, Val::Int(6)),
                (p::ENTRYID, Val::Bytes(one_off_entry_id(&a.name, &a.address))),
                (p::DISPLAY_NAME, Val::Text(name.clone())),
                (p::ADDRTYPE, Val::Text("SMTP".into())),
                (p::EMAIL, Val::Text(a.address.clone())),
                (p::SEARCH_KEY, Val::Bytes(search_key(&a.address))),
                (p::DISPLAY_TYPE, Val::Int(0)),
                (p::DISPLAY_NAME_7BIT, Val::Text(name)),
                (p::SEND_RICH_INFO, Val::Bool(false)),
            ]);
            rows.push(Row { id: i as u32, ver: self.ver(), cells });
        }
        let mut rbig = SubnodeIds::new(0x100);
        let pages = ltp::build_tc(&self.recipients.clone(), &rows, &mut rbig);
        subs.push(self.write_node(NID_RECIPIENT_TABLE, pages, rbig)?);

        if !attachments.is_empty() {
            let mut rows = Vec::new();
            for (i, a) in attachments.iter().enumerate() {
                let anid = nid_of(0x100 + i as u32, T_ATTACHMENT);
                let name = if !a.filename.is_empty() {
                    a.filename.clone()
                } else if a.content_type == "message/rfc822" {
                    "message.eml".into()
                } else {
                    format!("attachment-{}", i + 1)
                };
                let size = a.content.len() as i64;
                let mut aprops: Vec<(u16, u16, Val)> = vec![
                    (p::ATTACH_METHOD, pt::I4, Val::Int(1)), // ATTACH_BY_VALUE
                    (p::ATTACH_SIZE, pt::I4, Val::Int(size)),
                    (p::RENDERING_POSITION, pt::I4, Val::Int(0xffff_ffff)),
                    (p::ATTACH_DATA, pt::BINARY, Val::Bytes(a.content.clone())),
                    (p::ATTACH_LONG_FILENAME, pt::UNICODE, Val::Text(name.clone())),
                    (p::ATTACH_FILENAME, pt::UNICODE, Val::Text(short_name(&name))),
                    (p::DISPLAY_NAME, pt::UNICODE, Val::Text(name.clone())),
                    (p::ATTACH_MIME_TAG, pt::UNICODE, Val::Text(if a.content_type.is_empty() { "application/octet-stream".into() } else { a.content_type.clone() })),
                    (p::OBJECT_TYPE, pt::I4, Val::Int(7)), // MAPI_ATTACH
                ];
                if let Some(ext) = Path::new(&name).extension() {
                    aprops.push((p::ATTACH_EXTENSION, pt::UNICODE, Val::Text(format!(".{}", ext.to_string_lossy()))));
                }
                if !a.content_id.is_empty() {
                    aprops.push((p::ATTACH_CONTENT_ID, pt::UNICODE, Val::Text(a.content_id.clone())));
                }
                if a.related {
                    aprops.push((p::ATTACHMENT_HIDDEN, pt::BOOLEAN, Val::Bool(true)));
                    aprops.push((p::ATTACH_FLAGS, pt::I4, Val::Int(4))); // ATT_MHTML_REF
                }
                let mut abig = SubnodeIds::new(1);
                let pages = ltp::build_pc(&aprops, &mut abig);
                subs.push(self.write_node(anid, pages, abig)?);
                let cells = BTreeMap::from([
                    (p::ATTACH_SIZE, Val::Int(size)),
                    (p::ATTACH_FILENAME, Val::Text(name)),
                    (p::ATTACH_METHOD, Val::Int(1)),
                    (p::RENDERING_POSITION, Val::Int(0xffff_ffff)),
                ]);
                rows.push(Row { id: anid, ver: self.ver(), cells });
            }
            let mut tbig = SubnodeIds::new(0x200);
            let pages = ltp::build_tc(&self.attachments.clone(), &rows, &mut tbig);
            subs.push(self.write_node(NID_ATTACHMENT_TABLE, pages, tbig)?);
        }

        let pc = ltp::build_pc(&props, &mut big);
        for (vnid, chunks) in std::mem::take(&mut big.values) {
            let refs: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
            subs.push(SubEntry { nid: vnid, bid_data: self.ndb.write_chunks(&refs)?, bid_sub: 0 });
        }
        let refs: Vec<&[u8]> = pc.iter().map(Vec::as_slice).collect();
        let data = self.ndb.write_chunks(&refs)?;
        let sub = self.ndb.write_subnodes(&mut subs)?;
        self.ndb.add_node(nid, folder, data, sub);

        // Contents table row: the message's properties in the template's columns.
        let mut cells = BTreeMap::new();
        for (id, t, v) in props {
            match (t, v) {
                (pt::BINARY, Val::Bytes(b)) if b.len() > 255 => {} // big binaries stay out of the table
                (pt::UNICODE, Val::Text(s)) if s.chars().count() > 255 => {
                    cells.insert(id, Val::Text(s.chars().take(255).collect()));
                }
                (_, v) => {
                    cells.insert(id, v);
                }
            }
        }
        let ver = self.ver();
        let f = self.folders.get_mut(&folder).expect("folder");
        f.rows.push(Row { id: nid, ver, cells });
        f.count += 1;
        if !seen {
            f.unread += 1;
        }
        Ok(())
    }

    /// Properties of a folder (also the cells of its row in the parent's list).
    fn folder_props(f: &Folder) -> Vec<(u16, u16, Val)> {
        vec![
            (p::DISPLAY_NAME, pt::UNICODE, Val::Text(f.name.clone())),
            (p::CONTENT_COUNT, pt::I4, Val::Int(f.count)),
            (p::CONTENT_UNREAD, pt::I4, Val::Int(f.unread)),
            (p::SUBFOLDERS, pt::BOOLEAN, Val::Bool(!f.children.is_empty())),
            (p::CONTAINER_CLASS, pt::UNICODE, Val::Text("IPF.Note".into())),
        ]
    }

    fn folder_row(&mut self, nid: u32) -> Row {
        let cells = Self::folder_props(&self.folders[&nid]).into_iter().map(|(id, _, v)| (id, v)).collect();
        Row { id: nid, ver: self.ver(), cells }
    }

    /// Copy a template node (its subnodes recursively).
    fn copy_template(&mut self, node: &ndb::Node) -> ApiResult<()> {
        fn subtree(w: &mut NdbWriter, subs: &BTreeMap<u32, ndb::Node>) -> ApiResult<u64> {
            let mut entries = Vec::new();
            for s in subs.values() {
                let bid_data = w.write_data(&s.data)?;
                let bid_sub = subtree(w, &s.subs)?;
                entries.push(SubEntry { nid: s.nid, bid_data, bid_sub });
            }
            w.write_subnodes(&mut entries)
        }
        let data = self.ndb.write_data(&node.data)?;
        let sub = subtree(&mut self.ndb, &node.subs)?;
        self.ndb.add_node(node.nid, node.parent, data, sub);
        Ok(())
    }

    /// Write folders, the rebuilt top-level folder list, the template's
    /// nodes and the indexes. Returns the file size.
    pub fn finish(mut self) -> ApiResult<u64> {
        let index = |nid: u32| nid >> 5;
        // Folders and their three tables.
        for nid in self.order.clone() {
            let (parent, children) = {
                let f = &self.folders[&nid];
                (f.parent, f.children.clone())
            };
            let mut big = SubnodeIds::new(1);
            let pages = ltp::build_pc(&Self::folder_props(&self.folders[&nid]), &mut big);
            self.write_top(nid, parent, pages, big)?;
            let i = index(nid);
            let rows: Vec<Row> = children.iter().map(|c| self.folder_row(*c)).collect();
            let mut hb = SubnodeIds::new(1);
            let pages = ltp::build_tc(&self.hierarchy.clone(), &rows, &mut hb);
            self.write_top(nid_of(i, T_HIERARCHY), 0, pages, hb)?;
            let rows = std::mem::take(&mut self.folders.get_mut(&nid).expect("folder").rows);
            let mut cb = SubnodeIds::new(1);
            let pages = ltp::build_tc(&self.contents.clone(), &rows, &mut cb);
            self.write_top(nid_of(i, T_CONTENTS), 0, pages, cb)?;
            let mut ab = SubnodeIds::new(1);
            let pages = ltp::build_tc(&self.assoc.clone(), &[], &mut ab);
            self.write_top(nid_of(i, T_ASSOC), 0, pages, ab)?;
        }
        // The IPM subtree's folder list: its rows (Deleted Items) plus the
        // exported top-level folders.
        let ipm_table_nid = nid_of(index(NID_IPM_SUBTREE), T_HIERARCHY);
        let ipm_node = self.template.nodes.get(&ipm_table_nid).cloned().ok_or_else(|| ApiError::msg("Damaged template"))?;
        let layout = ltp::parse_tc(&ipm_node)?;
        let mut rows: Vec<Row> = ltp::parse_tc_rows(&ipm_node, &layout)?
            .into_iter()
            .map(|cells| {
                let int = |k: u16| match cells.get(&k) {
                    Some(Val::Int(i)) => *i as u32,
                    _ => 0,
                };
                Row { id: int(0x67f2), ver: int(0x67f3), cells }
            })
            .collect();
        let tops: Vec<u32> = self.order.iter().copied().filter(|n| self.folders[n].parent == NID_IPM_SUBTREE).collect();
        for nid in tops {
            let r = self.folder_row(nid);
            rows.push(r);
        }
        let mut ib = SubnodeIds::new(1);
        let pages = ltp::build_tc(&layout, &rows, &mut ib);
        self.write_top(ipm_table_nid, ipm_node.parent, pages, ib)?;
        // The message store: a fresh unique id and the chosen name.
        let store = self.template.nodes.get(&NID_MESSAGE_STORE).cloned().ok_or_else(|| ApiError::msg("Damaged template"))?;
        let store_props = ltp::parse_pc(&store)?;
        let old_uid = match store_props.get(&p::RECORD_KEY) {
            Some((_, ltp::Raw::Bytes(b))) => b.clone(),
            _ => Vec::new(),
        };
        let uid = random16();
        let props: Vec<(u16, u16, Val)> = store_props
            .into_iter()
            .map(|(id, (t, raw))| {
                let v = match raw {
                    ltp::Raw::Inline(x) => Val::Bits(x),
                    ltp::Raw::Bytes(b) if id == p::RECORD_KEY => {
                        let _ = b;
                        Val::Bytes(uid.clone())
                    }
                    ltp::Raw::Bytes(mut b) if STORE_UID_PROPS.contains(&id) && b.len() >= 20 && b[4..20] == old_uid[..] => {
                        b[4..20].copy_from_slice(&uid);
                        Val::Bytes(b)
                    }
                    ltp::Raw::Bytes(_) if id == p::DISPLAY_NAME => Val::Text(self.store_name.clone()),
                    ltp::Raw::Bytes(b) => Val::Bytes(b),
                };
                (id, t, v)
            })
            .collect();
        let mut sb = SubnodeIds::new(1);
        let pages = ltp::build_pc(&props, &mut sb);
        self.write_top(NID_MESSAGE_STORE, store.parent, pages, sb)?;
        // Everything else of the template unchanged.
        let others: Vec<ndb::Node> = self.template.nodes.values().filter(|n| n.nid != NID_MESSAGE_STORE && n.nid != ipm_table_nid).cloned().collect();
        for node in &others {
            self.copy_template(node)?;
        }
        let last_folder = self.next_folder - 1;
        for t in [T_FOLDER, T_HIERARCHY, T_CONTENTS, T_ASSOC] {
            self.rgnid[t as usize] = self.rgnid[t as usize].max(last_folder);
        }
        self.rgnid[T_MESSAGE as usize] = self.rgnid[T_MESSAGE as usize].max(self.next_message - 1);
        let header = self.template.header.clone();
        let rgnid = self.rgnid;
        self.ndb.finish(&header, &rgnid)
    }
}
