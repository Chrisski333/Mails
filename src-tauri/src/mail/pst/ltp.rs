//! Lists, tables and properties (LTP) layer of Outlook data files, after
//! [MS-PST] section 2.3. It sits on top of the node database (ndb.rs):
//!
//! * Heap-on-node (HN): a node's data stream divided into small
//!   allocations, addressed by heap ids (HID). A heap spans one or more
//!   blocks ("pages") of at most 8176 bytes.
//! * BTree-on-heap (BTH): a sorted key/value tree stored in a heap.
//! * Property context (PC): the properties of a folder, message or
//!   attachment, as a BTH keyed by property id.
//! * Table context (TC): a table (folder list, message list, recipients,
//!   attachments) with fixed-size rows and a row index.
//!
//! Values larger than 3580 bytes (the biggest heap allocation Outlook
//! accepts) are stored in subnodes of the node instead.
//!
//! The module parses (the template file) and builds these structures.

use super::ndb::{Node, rd16, rd32, wr16, wr32};
use crate::error::{ApiError, ApiResult};
use std::collections::BTreeMap;

/// Largest heap allocation Outlook accepts ([MS-PST] 2.3.3.3).
pub const MAX_ALLOC: usize = 3580;
/// Largest heap page (= one data block).
pub const MAX_PAGE: usize = 8176;

/// Property types ([MS-OXCDATA] 2.11.1).
pub mod pt {
    pub const I2: u16 = 0x0002;
    pub const I4: u16 = 0x0003;
    pub const R4: u16 = 0x0004;
    pub const R8: u16 = 0x0005;
    pub const CURRENCY: u16 = 0x0006;
    pub const APPTIME: u16 = 0x0007;
    pub const ERROR: u16 = 0x000a;
    pub const BOOLEAN: u16 = 0x000b;
    pub const I8: u16 = 0x0014;
    pub const STRING8: u16 = 0x001e;
    pub const UNICODE: u16 = 0x001f;
    pub const SYSTIME: u16 = 0x0040;
    pub const BINARY: u16 = 0x0102;
}

/// Types whose value fits in the 4 bytes of a PC record.
fn inline(t: u16) -> bool {
    matches!(t, pt::I2 | pt::I4 | pt::R4 | pt::ERROR | pt::BOOLEAN)
}

/// Fixed-size types (their size in a table row).
fn fixed(t: u16) -> bool {
    matches!(t, pt::I2 | pt::I4 | pt::R4 | pt::ERROR | pt::BOOLEAN | pt::R8 | pt::CURRENCY | pt::APPTIME | pt::I8 | pt::SYSTIME)
}

/// A property value to write.
#[derive(Clone, Debug)]
pub enum Val {
    Int(i64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    /// The 4 bytes of an inline value as they were read (template).
    Bits(u32),
}

impl Val {
    fn bytes(&self, t: u16) -> Vec<u8> {
        match self {
            Val::Bytes(b) => b.clone(),
            Val::Text(s) if t == pt::STRING8 => s.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect(),
            Val::Text(s) => s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            Val::Int(i) => i.to_le_bytes().to_vec(),
            Val::Bool(b) => vec![*b as u8],
            Val::Bits(b) => b.to_le_bytes().to_vec(),
        }
    }
    fn int(&self) -> i64 {
        match self {
            Val::Int(i) => *i,
            Val::Bool(b) => *b as i64,
            Val::Bits(b) => *b as i64,
            _ => 0,
        }
    }
    fn is_empty(&self) -> bool {
        matches!(self, Val::Text(s) if s.is_empty())
    }
}

/// A parsed property value from the template: inline number or bytes.
#[derive(Clone, Debug)]
pub enum Raw {
    Inline(u32),
    Bytes(Vec<u8>),
}

/* ------------------------------------------------------------------ */
/* Parsing                                                             */
/* ------------------------------------------------------------------ */

/// A heap of a single-block node (the template's nodes all are).
struct Heap<'a> {
    page: &'a [u8],
    client_sig: u8,
    root: u32,
}

impl<'a> Heap<'a> {
    fn parse(data: &'a [u8]) -> ApiResult<Self> {
        if data.len() < 12 || data[2] != 0xec {
            return Err(ApiError::msg("Not a heap"));
        }
        Ok(Self { page: data, client_sig: data[3], root: rd32(data, 4) })
    }
    fn alloc(&self, hid: u32) -> &'a [u8] {
        if hid == 0 || hid >> 16 != 0 {
            return &[];
        }
        let index = ((hid >> 5) & 0x7ff) as usize;
        let map = rd16(self.page, 0) as usize;
        let start = rd16(self.page, map + 4 + (index - 1) * 2) as usize;
        let end = rd16(self.page, map + 4 + index * 2) as usize;
        self.page.get(start..end).unwrap_or(&[])
    }
    /// All records of a BTH: (key, value).
    fn bth(&self, hid: u32) -> ApiResult<Vec<(&'a [u8], &'a [u8])>> {
        let h = self.alloc(hid);
        if h.len() < 8 || h[0] != 0xb5 {
            return Err(ApiError::msg("Not a BTH"));
        }
        let (cb_key, cb_ent, levels, root) = (h[1] as usize, h[2] as usize, h[3], rd32(h, 4));
        let mut out = Vec::new();
        fn walk<'a>(heap: &Heap<'a>, id: u32, level: u8, k: usize, e: usize, out: &mut Vec<(&'a [u8], &'a [u8])>) {
            if id == 0 {
                return;
            }
            let a = heap.alloc(id);
            let size = if level > 0 { k + 4 } else { k + e };
            let mut o = 0;
            while o + size <= a.len() {
                if level > 0 {
                    walk(heap, rd32(a, o + k), level - 1, k, e, out);
                } else {
                    out.push((&a[o..o + k], &a[o + k..o + size]));
                }
                o += size;
            }
        }
        walk(self, root, levels, cb_key, cb_ent, &mut out);
        Ok(out)
    }
}

/// Parse a property context: property id → (type, value).
pub fn parse_pc(node: &Node) -> ApiResult<BTreeMap<u16, (u16, Raw)>> {
    let heap = Heap::parse(&node.data)?;
    if heap.client_sig != 0xbc {
        return Err(ApiError::msg("Not a property context"));
    }
    let mut props = BTreeMap::new();
    for (key, value) in heap.bth(heap.root)? {
        let (id, t, r) = (rd16(key, 0), rd16(value, 0), rd32(value, 2));
        let v = if inline(t) {
            Raw::Inline(r)
        } else if r & 0x1f == 0 {
            Raw::Bytes(heap.alloc(r).to_vec())
        } else {
            Raw::Bytes(node.subs.get(&r).map(|s| s.data.clone()).unwrap_or_default())
        };
        props.insert(id, (t, v));
    }
    Ok(props)
}

/// A column of a table context.
#[derive(Clone, Debug)]
pub struct Column {
    pub tag: u32,
    pub ib: u16,
    pub cb: u8,
    pub bit: u8,
}

impl Column {
    pub fn id(&self) -> u16 {
        (self.tag >> 16) as u16
    }
    pub fn kind(&self) -> u16 {
        (self.tag & 0xffff) as u16
    }
}

/// The column layout of a table (taken from the template's tables).
#[derive(Clone, Debug)]
pub struct Layout {
    pub columns: Vec<Column>,
    pub rgib: [u16; 4],
}

/// Parse a table context's column layout.
pub fn parse_tc(node: &Node) -> ApiResult<Layout> {
    let heap = Heap::parse(&node.data)?;
    if heap.client_sig != 0x7c {
        return Err(ApiError::msg("Not a table context"));
    }
    let info = heap.alloc(heap.root);
    if info.len() < 22 {
        return Err(ApiError::msg("Damaged table"));
    }
    let count = info[1] as usize;
    let rgib = [rd16(info, 2), rd16(info, 4), rd16(info, 6), rd16(info, 8)];
    let columns = (0..count)
        .map(|i| {
            let o = 22 + i * 8;
            Column { tag: rd32(info, o), ib: rd16(info, o + 4), cb: info[o + 6], bit: info[o + 7] }
        })
        .collect();
    Ok(Layout { columns, rgib })
}

/// The rows of a table context (cells by property id).
pub fn parse_tc_rows(node: &Node, layout: &Layout) -> ApiResult<Vec<BTreeMap<u16, Val>>> {
    let heap = Heap::parse(&node.data)?;
    let info = heap.alloc(heap.root);
    let hnid = rd32(info, 14);
    let rows: Vec<u8> = if hnid == 0 {
        Vec::new()
    } else if hnid & 0x1f == 0 {
        heap.alloc(hnid).to_vec()
    } else {
        node.subs.get(&hnid).map(|s| s.data.clone()).unwrap_or_default()
    };
    let size = layout.rgib[3] as usize;
    let mut out = Vec::new();
    if size == 0 {
        return Ok(out);
    }
    for row in rows.chunks_exact(size) {
        let mut cells = BTreeMap::new();
        for c in &layout.columns {
            if row[layout.rgib[2] as usize + (c.bit >> 3) as usize] & (0x80 >> (c.bit & 7)) == 0 {
                continue;
            }
            let ib = c.ib as usize;
            let raw: u64 = match c.cb {
                8 => super::ndb::rd64(row, ib),
                4 => rd32(row, ib) as u64,
                2 => rd16(row, ib) as u64,
                _ => row[ib] as u64,
            };
            let v = if fixed(c.kind()) {
                Val::Int(raw as i64)
            } else if raw as u32 & 0x1f == 0 {
                Val::Bytes(heap.alloc(raw as u32).to_vec())
            } else {
                Val::Bytes(node.subs.get(&(raw as u32)).map(|s| s.data.clone()).unwrap_or_default())
            };
            cells.insert(c.id(), v);
        }
        out.push(cells);
    }
    Ok(out)
}

/* ------------------------------------------------------------------ */
/* Building                                                            */
/* ------------------------------------------------------------------ */

/// Collects heap allocations and lays them out in pages. Allocations are
/// numbered per page; a HID encodes page and index.
struct HeapBuilder {
    client_sig: u8,
    pages: Vec<(Vec<Vec<u8>>, usize)>,
}

impl HeapBuilder {
    fn new(client_sig: u8) -> Self {
        Self { client_sig, pages: vec![(Vec::new(), 0)] }
    }

    /// Header size of heap page n ([MS-PST] 2.3.1.2 - 2.3.1.4).
    fn header_size(n: usize) -> usize {
        if n == 0 {
            12
        } else if n % 128 == 8 {
            66
        } else {
            2
        }
    }

    /// Add an allocation; returns its HID.
    fn add(&mut self, buf: Vec<u8>) -> u32 {
        assert!(buf.len() <= MAX_ALLOC, "heap allocation too big");
        let mut n = self.pages.len() - 1;
        let fits = |p: &(Vec<Vec<u8>>, usize), k: usize| Self::header_size(k) + p.1 + buf.len() + 1 + 6 + 2 * (p.0.len() + 2) <= MAX_PAGE;
        if !fits(&self.pages[n], n) {
            self.pages.push((Vec::new(), 0));
            n += 1;
        }
        let page = &mut self.pages[n];
        page.1 += buf.len();
        page.0.push(buf);
        ((n as u32) << 16) | ((page.0.len() as u32) << 5)
    }

    /// Replace an allocation (used for records filled in last).
    fn set(&mut self, hid: u32, buf: Vec<u8>) {
        let page = &mut self.pages[(hid >> 16) as usize];
        let index = ((hid >> 5) & 0x7ff) as usize - 1;
        page.1 = page.1 + buf.len() - page.0[index].len();
        page.0[index] = buf;
    }

    /// Encode the heap: one buffer per page (= per block).
    fn finish(self, user_root: u32) -> Vec<Vec<u8>> {
        self.pages
            .into_iter()
            .enumerate()
            .map(|(n, (allocs, _))| {
                let head = Self::header_size(n);
                let mut body = vec![0u8; head];
                for a in &allocs {
                    body.extend_from_slice(a);
                }
                let map_at = body.len() + (body.len() & 1);
                let mut out = vec![0u8; map_at + 4 + 2 * (allocs.len() + 1)];
                out[..body.len()].copy_from_slice(&body);
                wr16(&mut out, map_at as u16, 0); // ibHnpm
                if n == 0 {
                    out[2] = 0xec; // bSig
                    out[3] = self.client_sig;
                    wr32(&mut out, user_root, 4);
                }
                wr16(&mut out, allocs.len() as u16, map_at); // cAlloc
                let mut at = head;
                wr16(&mut out, at as u16, map_at + 4);
                for (i, a) in allocs.iter().enumerate() {
                    at += a.len();
                    wr16(&mut out, at as u16, map_at + 6 + i * 2);
                }
                out
            })
            .collect()
    }
}

/// Build a BTH from records sorted by key; returns the HID of its header.
fn build_bth(heap: &mut HeapBuilder, cb_key: u8, cb_ent: u8, records: Vec<(Vec<u8>, Vec<u8>)>, header_hid: u32) -> u32 {
    let mut header = vec![0u8; 8];
    header[0] = 0xb5;
    header[1] = cb_key;
    header[2] = cb_ent;
    if records.is_empty() {
        heap.set(header_hid, header);
        return header_hid;
    }
    let mut level = 0u8;
    let mut size = cb_key as usize + cb_ent as usize;
    let mut nodes = records;
    loop {
        let per = MAX_ALLOC / size;
        let mut next = Vec::new();
        for part in nodes.chunks(per) {
            let buf: Vec<u8> = part.iter().flat_map(|(k, v)| k.iter().chain(v.iter()).copied()).collect();
            let hid = heap.add(buf);
            next.push((part[0].0.clone(), hid.to_le_bytes().to_vec()));
        }
        if next.len() == 1 {
            header[3] = level;
            header[4..8].copy_from_slice(&next[0].1);
            heap.set(header_hid, header);
            return header_hid;
        }
        nodes = next;
        level += 1;
        size = cb_key as usize + 4;
    }
}

/// Values too big for the heap go into subnodes (NID_TYPE_LTP).
pub struct SubnodeIds {
    next: u32,
    pub values: Vec<(u32, Vec<Vec<u8>>)>,
}

impl SubnodeIds {
    pub fn new(start: u32) -> Self {
        Self { next: start, values: Vec::new() }
    }
    /// Store data (as chunks, one block each); returns the subnode id.
    pub fn store(&mut self, chunks: Vec<Vec<u8>>) -> u32 {
        let nid = (self.next << 5) | 0x1f;
        self.next += 1;
        self.values.push((nid, chunks));
        nid
    }
    fn store_bytes(&mut self, data: Vec<u8>) -> u32 {
        let chunks = data.chunks(super::ndb::MAX_BLOCK_DATA).map(<[u8]>::to_vec).collect();
        self.store(chunks)
    }
}

/// Build a property context: (id, type, value) → heap pages.
pub fn build_pc(props: &[(u16, u16, Val)], big: &mut SubnodeIds) -> Vec<Vec<u8>> {
    let mut heap = HeapBuilder::new(0xbc);
    let header_hid = heap.add(vec![0u8; 8]); // BTH header at HID 0x20, like Outlook
    let mut sorted: Vec<&(u16, u16, Val)> = props.iter().collect();
    sorted.sort_by_key(|p| p.0);
    let mut records = Vec::new();
    for (id, t, v) in sorted {
        let mut value = vec![0u8; 6];
        wr16(&mut value, *t, 0);
        if let Val::Bits(b) = v {
            wr32(&mut value, *b, 2);
        } else if inline(*t) {
            match t {
                &pt::R4 => value[2..6].copy_from_slice(&(v.int() as f32).to_le_bytes()),
                &pt::I2 => wr16(&mut value, v.int() as u16, 2),
                _ => wr32(&mut value, v.int() as u32, 2),
            }
        } else {
            let bytes = v.bytes(*t);
            let r = if bytes.is_empty() {
                0
            } else if bytes.len() > MAX_ALLOC {
                big.store_bytes(bytes)
            } else {
                heap.add(bytes)
            };
            wr32(&mut value, r, 2);
        }
        records.push((id.to_le_bytes().to_vec(), value));
    }
    let root = build_bth(&mut heap, 2, 6, records, header_hid);
    heap.finish(root)
}

/// One row of a table: row id, version and cells by property id.
pub struct Row {
    pub id: u32,
    pub ver: u32,
    pub cells: BTreeMap<u16, Val>,
}

/// Build a table context with a template's column layout.
pub fn build_tc(layout: &Layout, rows: &[Row], big: &mut SubnodeIds) -> Vec<Vec<u8>> {
    let mut heap = HeapBuilder::new(0x7c);
    // Outlook's order: row index BTH header (HID 0x20), then TCINFO (0x40).
    let index_hid = heap.add(vec![0u8; 8]);
    let info_hid = heap.add(vec![0u8; 22 + layout.columns.len() * 8]);
    let row_size = layout.rgib[3] as usize;
    let bits_at = layout.rgib[2] as usize;
    let mut matrix = vec![0u8; row_size * rows.len()];
    for (i, r) in rows.iter().enumerate() {
        let row = &mut matrix[i * row_size..(i + 1) * row_size];
        for c in &layout.columns {
            let v = match c.id() {
                0x67f2 => Val::Int(r.id as i64), // PidTagLtpRowId
                0x67f3 => Val::Int(r.ver as i64), // PidTagLtpRowVer
                id => match r.cells.get(&id) {
                    Some(v) if !v.is_empty() => v.clone(),
                    _ => continue,
                },
            };
            let ib = c.ib as usize;
            if fixed(c.kind()) {
                match c.cb {
                    8 => row[ib..ib + 8].copy_from_slice(&if c.kind() == pt::R8 { (v.int() as f64).to_le_bytes() } else { v.int().to_le_bytes() }),
                    4 => wr32(row, v.int() as u32, ib),
                    2 => wr16(row, v.int() as u16, ib),
                    _ => row[ib] = v.int() as u8,
                }
            } else {
                let bytes = v.bytes(c.kind());
                if bytes.is_empty() {
                    continue;
                }
                let r = if bytes.len() > MAX_ALLOC { big.store_bytes(bytes) } else { heap.add(bytes) };
                wr32(row, r, ib);
            }
            row[bits_at + (c.bit >> 3) as usize] |= 0x80 >> (c.bit & 7); // cell exists
        }
    }
    // Row index: BTH of (row id → row number), sorted by row id.
    let mut index: Vec<(u32, u32)> = rows.iter().enumerate().map(|(i, r)| (r.id, i as u32)).collect();
    index.sort_by_key(|x| x.0);
    let records = index.into_iter().map(|(id, i)| (id.to_le_bytes().to_vec(), i.to_le_bytes().to_vec())).collect();
    let row_index = build_bth(&mut heap, 4, 4, records, index_hid);
    // Row matrix: in the heap when small, else in a subnode whose blocks
    // each hold whole rows (all but the last padded to 8176 bytes, as
    // Outlook writes them).
    let hnid_rows = if matrix.is_empty() {
        0
    } else if matrix.len() <= MAX_ALLOC {
        heap.add(matrix)
    } else {
        let per = MAX_PAGE / row_size * row_size;
        let n = matrix.len().div_ceil(per);
        let chunks = matrix
            .chunks(per)
            .enumerate()
            .map(|(k, part)| {
                let mut c = part.to_vec();
                if k + 1 < n {
                    c.resize(MAX_PAGE, 0);
                }
                c
            })
            .collect();
        big.store(chunks)
    };
    let mut info = vec![0u8; 22 + layout.columns.len() * 8];
    info[0] = 0x7c;
    info[1] = layout.columns.len() as u8;
    for (i, v) in layout.rgib.iter().enumerate() {
        wr16(&mut info, *v, 2 + i * 2);
    }
    wr32(&mut info, row_index, 10);
    wr32(&mut info, hnid_rows, 14);
    for (i, c) in layout.columns.iter().enumerate() {
        let o = 22 + i * 8;
        wr32(&mut info, c.tag, o);
        wr16(&mut info, c.ib, o + 4);
        info[o + 6] = c.cb;
        info[o + 7] = c.bit;
    }
    heap.set(info_hid, info);
    heap.finish(info_hid)
}
