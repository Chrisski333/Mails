//! Node database (NDB) layer of Outlook data files (.pst, Unicode format),
//! after Microsoft's open specification [MS-PST], section 2.2.
//!
//! A PST file is a database of "nodes". Each node has an id (NID), a parent
//! NID, a data stream and optionally a tree of "subnodes" (nodes that belong
//! to it alone, e.g. the attachments of a message). Data streams are stored
//! in "blocks" of at most 8 KiB; bigger streams use a tree of block lists
//! (XBLOCK / XXBLOCK). Two B-trees index everything: the node B-tree (NBT,
//! NID → data/subnode block) and the block B-tree (BBT, block id → file
//! offset and size). Allocation maps (AMap) record which 64-byte slots of
//! the file are in use.
//!
//! This module offers:
//! * `read_pst`: a small reader that loads all nodes of a (small) PST file
//!   into memory - used for the empty Outlook data file that serves as
//!   template (see `write.rs`) and in tests. Big files are read for the
//!   import by Microsoft's `outlook-pst` crate (`read.rs`).
//! * `NdbWriter`: writes a new PST file from scratch: blocks, data trees,
//!   subnode trees, both B-trees, the allocation maps, the density list and
//!   the header with its checksums.
//!
//! Only the Unicode (64-bit) format is written: it has no 2 GB limit and is
//! what every Outlook since 2003 creates. Blocks are written unencoded
//! (bCryptMethod = NDB_CRYPT_NONE), which Outlook accepts.

use crate::error::{ApiError, ApiResult};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

pub const PAGE_SIZE: u64 = 512;
/// Usable bytes of a page (the rest is the 16-byte page trailer).
const PAGE_DATA: usize = 496;
const BLOCK_TRAILER: usize = 16;
/// Largest payload of one data block.
pub const MAX_BLOCK_DATA: usize = 8192 - BLOCK_TRAILER; // 8176
/// Block ids in an XBLOCK / XXBLOCK: (8176 - 8) / 8.
const XBLOCK_MAX: usize = 1021;
/// Entries of an SLBLOCK: (8176 - 8) / 24.
const SLBLOCK_MAX: usize = 340;
/// Entries of an SIBLOCK: (8176 - 8) / 16.
const SIBLOCK_MAX: usize = 510;
const DLIST_OFFSET: u64 = 0x4200;
pub const AMAP_FIRST: u64 = 0x4400;
/// Bytes covered by one allocation map: 496 bytes · 8 bits · 64 bytes.
pub const AMAP_RANGE: u64 = (PAGE_DATA * 8 * 64) as u64;
const PMAP_EVERY: usize = 8;
const FMAP_FIRST: usize = 128;
const FMAP_EVERY: usize = PAGE_DATA;
const FPMAP_FIRST: usize = 128 * 64;
const FPMAP_EVERY: usize = PAGE_DATA * 64;

/// Page types.
const PT_BBT: u8 = 0x80;
const PT_NBT: u8 = 0x81;
const PT_FMAP: u8 = 0x82;
const PT_PMAP: u8 = 0x83;
const PT_AMAP: u8 = 0x84;
const PT_FPMAP: u8 = 0x85;
const PT_DL: u8 = 0x86;

/// Header field offsets (Unicode header, [MS-PST] 2.2.2.6).
mod h {
    pub const CRC_PARTIAL: usize = 4;
    pub const VER: usize = 10;
    pub const BID_NEXT_P: usize = 32;
    pub const UNIQUE: usize = 40;
    pub const RGNID: usize = 44;
    pub const FILE_EOF: usize = 184;
    pub const AMAP_LAST: usize = 192;
    pub const AMAP_FREE: usize = 200;
    pub const PMAP_FREE: usize = 208;
    pub const NBT_BID: usize = 216;
    pub const NBT_IB: usize = 224;
    pub const BBT_BID: usize = 232;
    pub const BBT_IB: usize = 240;
    pub const AMAP_VALID: usize = 248;
    pub const RGB_FM: usize = 256;
    pub const RGB_FP: usize = 384;
    pub const SENTINEL: usize = 512;
    pub const CRYPT: usize = 513;
    pub const BID_NEXT_B: usize = 516;
    pub const CRC_FULL: usize = 524;
}
pub const HEADER_SIZE: usize = 564;

/* ------------------------------------------------------------------ */
/* Checksums and little helpers                                        */
/* ------------------------------------------------------------------ */

/// The CRC of [MS-PST] 5.3: the usual CRC-32 polynomial (reflected), but
/// it starts at 0 and the result is not inverted.
pub fn crc32(buf: &[u8]) -> u32 {
    static TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    buf.iter().fold(0u32, |crc, &b| TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8))
}

/// Signature of a block or page: its file offset and id folded to 16 bits ([MS-PST] 5.5).
pub fn compute_sig(ib: u64, bid: u64) -> u16 {
    let x = ib ^ bid;
    (((x >> 16) ^ x) & 0xffff) as u16
}

pub fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}
pub fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"))
}
pub fn wr16(b: &mut [u8], v: u16, o: usize) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn wr32(b: &mut [u8], v: u32, o: usize) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn wr64(b: &mut [u8], v: u64, o: usize) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Size of a block on disk: payload plus trailer, rounded up to 64 bytes.
pub fn block_span(cb: usize) -> u64 {
    (cb + BLOCK_TRAILER).div_ceil(64) as u64 * 64
}

/// Number of map pages (AMap, PMap, FMap, FPMap) at the start of AMap region i.
pub fn map_pages(i: usize) -> u64 {
    let pmap = i.is_multiple_of(PMAP_EVERY);
    let fmap = pmap && i >= FMAP_FIRST && (i - FMAP_FIRST).is_multiple_of(FMAP_EVERY);
    let fpmap = pmap && i >= FPMAP_FIRST && (i - FPMAP_FIRST).is_multiple_of(FPMAP_EVERY);
    1 + pmap as u64 + fmap as u64 + fpmap as u64
}

/// Decoding table of NDB_CRYPT_PERMUTE ("compressible encryption", mpbbI of
/// [MS-PST] 5.1): the template made by Outlook uses it.
const DECODE: [u8; 256] = [
    71, 241, 180, 230, 11, 106, 114, 72, 133, 78, 158, 235, 226, 248, 148, 83,
    224, 187, 160, 2, 232, 90, 9, 171, 219, 227, 186, 198, 124, 195, 16, 221,
    57, 5, 150, 48, 245, 55, 96, 130, 140, 201, 19, 74, 107, 29, 243, 251,
    143, 38, 151, 202, 145, 23, 1, 196, 50, 45, 110, 49, 149, 255, 217, 35,
    209, 0, 94, 121, 220, 68, 59, 26, 40, 197, 97, 87, 32, 144, 61, 131,
    185, 67, 190, 103, 210, 70, 66, 118, 192, 109, 91, 126, 178, 15, 22, 41,
    60, 169, 3, 84, 13, 218, 93, 223, 246, 183, 199, 98, 205, 141, 6, 211,
    105, 92, 134, 214, 20, 247, 165, 102, 117, 172, 177, 233, 69, 33, 112, 12,
    135, 159, 116, 164, 34, 76, 111, 191, 31, 86, 170, 46, 179, 120, 51, 80,
    176, 163, 146, 188, 207, 25, 28, 167, 99, 203, 30, 77, 62, 75, 27, 155,
    79, 231, 240, 238, 173, 58, 181, 89, 4, 234, 64, 85, 37, 81, 229, 122,
    137, 56, 104, 82, 123, 252, 39, 174, 215, 189, 250, 7, 244, 204, 142, 95,
    239, 53, 156, 132, 43, 21, 213, 119, 52, 73, 182, 18, 10, 127, 113, 136,
    253, 157, 24, 65, 125, 147, 216, 88, 44, 206, 254, 36, 175, 222, 184, 54,
    200, 161, 128, 166, 153, 152, 168, 47, 14, 129, 101, 115, 228, 194, 162, 138,
    212, 225, 17, 208, 8, 139, 42, 242, 237, 154, 100, 63, 193, 108, 249, 236,
];

fn damaged(what: &str) -> ApiError {
    ApiError::new(format!("Damaged Outlook data file ({what})"), "PST_DAMAGED")
}

/* ------------------------------------------------------------------ */
/* Reader                                                              */
/* ------------------------------------------------------------------ */

/// A node with its data and subnodes.
#[derive(Clone, Default, Debug)]
pub struct Node {
    pub nid: u32,
    pub parent: u32,
    pub data: Vec<u8>,
    pub subs: BTreeMap<u32, Node>,
}

pub struct Pst {
    pub header: Vec<u8>,
    pub nodes: BTreeMap<u32, Node>,
}

/// Load every node of a Unicode PST file held in memory.
pub fn read_pst(file: &[u8]) -> ApiResult<Pst> {
    if file.len() < HEADER_SIZE || rd32(file, 0) != 0x4e44_4221 {
        return Err(ApiError::new("Not an Outlook data file", "PST_INVALID"));
    }
    if rd16(file, h::VER) < 23 {
        return Err(ApiError::new("Only the Unicode format of Outlook data files is supported", "PST_INVALID"));
    }
    let crypt = file[h::CRYPT];
    if crypt > 1 {
        return Err(ApiError::new("Unsupported encoding of the Outlook data file", "PST_INVALID"));
    }
    let header = file[..HEADER_SIZE].to_vec();
    let get = |ib: u64, len: usize| -> ApiResult<&[u8]> { file.get(ib as usize..ib as usize + len).ok_or_else(|| damaged("offset")) };
    // Walk a B-tree; `leaf` receives each leaf entry.
    fn walk<'a>(get: &dyn Fn(u64, usize) -> ApiResult<&'a [u8]>, ib: u64, kind: u8, leaf: &mut dyn FnMut(&[u8]), depth: u8) -> ApiResult<()> {
        let page = get(ib, PAGE_SIZE as usize)?;
        if page[PAGE_DATA] != kind || depth > 16 {
            return Err(damaged("B-tree page"));
        }
        let (count, cb, level) = (page[488] as usize, page[490] as usize, page[491]);
        for i in 0..count {
            let o = i * cb;
            if level > 0 {
                walk(get, rd64(page, o + 16), kind, leaf, depth + 1)?;
            } else {
                leaf(&page[o..o + cb]);
            }
        }
        Ok(())
    }
    let mut bbt: HashMap<u64, (u64, usize)> = HashMap::new();
    walk(&get, rd64(&header, h::BBT_IB), PT_BBT, &mut |e| {
        bbt.insert(rd64(e, 0) & !1, (rd64(e, 8), rd16(e, 16) as usize));
    }, 0)?;
    let block = |bid: u64| -> ApiResult<(Vec<u8>, bool)> {
        let &(ib, cb) = bbt.get(&(bid & !1)).ok_or_else(|| damaged("missing block"))?;
        let mut data = get(ib, cb)?.to_vec();
        let internal = bid & 2 != 0;
        if !internal && crypt == 1 {
            for b in data.iter_mut() {
                *b = DECODE[*b as usize];
            }
        }
        Ok((data, internal))
    };
    fn stream(block: &dyn Fn(u64) -> ApiResult<(Vec<u8>, bool)>, bid: u64, depth: u8) -> ApiResult<Vec<u8>> {
        if bid == 0 {
            return Ok(Vec::new());
        }
        let (data, internal) = block(bid)?;
        if !internal {
            return Ok(data);
        }
        if depth > 3 || data.len() < 8 {
            return Err(damaged("data tree"));
        }
        let mut out = Vec::new();
        for i in 0..rd16(&data, 2) as usize {
            out.extend(stream(block, rd64(&data, 8 + i * 8), depth + 1)?);
        }
        Ok(out)
    }
    fn subtree(block: &dyn Fn(u64) -> ApiResult<(Vec<u8>, bool)>, bid: u64, out: &mut BTreeMap<u32, Node>, depth: u8) -> ApiResult<()> {
        if bid == 0 {
            return Ok(());
        }
        if depth > 8 {
            return Err(damaged("subnode tree"));
        }
        let (b, _) = block(bid)?;
        let level = b[1];
        for i in 0..rd16(&b, 2) as usize {
            if level == 0 {
                let o = 8 + i * 24;
                let nid = rd32(&b, o);
                let mut subs = BTreeMap::new();
                subtree(block, rd64(&b, o + 16), &mut subs, depth + 1)?;
                out.insert(nid, Node { nid, parent: 0, data: stream(block, rd64(&b, o + 8), 0)?, subs });
            } else {
                subtree(block, rd64(&b, 8 + i * 16 + 8), out, depth + 1)?;
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    walk(&get, rd64(&header, h::NBT_IB), PT_NBT, &mut |e| entries.push((rd32(e, 0), rd64(e, 8), rd64(e, 16), rd32(e, 24))), 0)?;
    let mut nodes = BTreeMap::new();
    for (nid, data, sub, parent) in entries {
        let mut subs = BTreeMap::new();
        subtree(&block, sub, &mut subs, 0)?;
        nodes.insert(nid, Node { nid, parent, data: stream(&block, data, 0)?, subs });
    }
    Ok(Pst { header, nodes })
}

/* ------------------------------------------------------------------ */
/* Writer                                                              */
/* ------------------------------------------------------------------ */

/// A subnode entry for `write_subnodes`.
pub struct SubEntry {
    pub nid: u32,
    pub bid_data: u64,
    pub bid_sub: u64,
}

/// Writes a new Unicode PST file. Blocks are written as they are created
/// (memory use stays small even for big exports); the B-trees, maps and
/// header follow in `finish`.
///
/// Usage: `add_node(nid, parent, write_data(..), write_subnodes(..))` for
/// every node, then `finish(template_header, rgnid)`.
pub struct NdbWriter {
    file: File,
    /// Next free byte; the first region starts with its map pages.
    cursor: u64,
    /// One bitmap of 496 bytes per AMap region: 1 bit per 64 bytes.
    bitmaps: Vec<[u8; PAGE_DATA]>,
    /// Data block ids count in steps of 4.
    bid_next_b: u64,
    bid_next_p: u64,
    /// Block B-tree entries: (bid, ib, cb).
    bbt: Vec<(u64, u64, u16)>,
    /// Node B-tree entries: (nid, bid data, bid subnodes, parent).
    nbt: Vec<(u32, u64, u64, u32)>,
}

impl NdbWriter {
    /// Create the file (owner-only permissions: it holds private mail).
    pub fn create(path: &Path) -> ApiResult<Self> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut w = Self { file: opts.open(path)?, cursor: AMAP_FIRST, bitmaps: Vec::new(), bid_next_b: 4, bid_next_p: 1, bbt: Vec::new(), nbt: Vec::new() };
        w.region(0);
        Ok(w)
    }

    /// Continue the block and page ids of the template.
    pub fn start_ids(&mut self, bid_next_b: u64, bid_next_p: u64) {
        self.bid_next_b = bid_next_b.max(4);
        self.bid_next_p = bid_next_p.max(1);
    }

    /// Set up AMap region i: its map pages are allocated at its start.
    fn region(&mut self, i: usize) {
        while self.bitmaps.len() <= i {
            let mut bits = [0u8; PAGE_DATA];
            let n = self.bitmaps.len();
            // Each map page is 512 bytes = 8 slots = 1 byte of the bitmap.
            bits[..map_pages(n) as usize].fill(0xff);
            self.bitmaps.push(bits);
        }
    }

    /// Reserve `size` bytes (a multiple of 64) aligned to `align`.
    /// Allocations never cross the end of an AMap region or overlap its map pages.
    fn alloc(&mut self, size: u64, align: u64) -> u64 {
        let start = |i: u64| AMAP_FIRST + i * AMAP_RANGE;
        let mut at = self.cursor.div_ceil(align) * align;
        let mut r = (at - AMAP_FIRST) / AMAP_RANGE;
        let first_free = |r: u64| start(r) + map_pages(r as usize) * PAGE_SIZE;
        if at < first_free(r) {
            at = first_free(r);
        }
        if at + size > start(r + 1) {
            r += 1;
            at = first_free(r);
        }
        self.region(r as usize);
        let bits = &mut self.bitmaps[r as usize];
        let first = (at - start(r)) / 64;
        for b in first..first + size / 64 {
            bits[(b >> 3) as usize] |= 0x80 >> (b & 7);
        }
        self.cursor = at + size;
        at
    }

    fn write_at(&mut self, buf: &[u8], position: u64) -> ApiResult<()> {
        self.file.seek(SeekFrom::Start(position))?;
        self.file.write_all(buf)?;
        Ok(())
    }

    /// Write one block (payload at most 8176 bytes); returns its block id.
    pub fn write_block(&mut self, data: &[u8], internal: bool) -> ApiResult<u64> {
        if data.len() > MAX_BLOCK_DATA {
            return Err(ApiError::msg("Block too big"));
        }
        let span = block_span(data.len());
        let ib = self.alloc(span, 64);
        let bid = self.bid_next_b + if internal { 2 } else { 0 };
        self.bid_next_b += 4;
        let mut buf = vec![0u8; span as usize];
        buf[..data.len()].copy_from_slice(data);
        let t = span as usize - BLOCK_TRAILER;
        wr16(&mut buf, data.len() as u16, t);
        wr16(&mut buf, compute_sig(ib, bid), t + 2);
        wr32(&mut buf, crc32(data), t + 4);
        wr64(&mut buf, bid, t + 8);
        self.write_at(&buf, ib)?;
        self.bbt.push((bid, ib, data.len() as u16));
        Ok(bid)
    }

    /// Write a data stream split into 8176-byte blocks.
    pub fn write_data(&mut self, data: &[u8]) -> ApiResult<u64> {
        let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(MAX_BLOCK_DATA).collect() };
        self.write_chunks(&chunks)
    }

    /// Write a data stream whose chunks become one block each (heap pages
    /// and table rows must not be split across blocks). Returns the block
    /// id of the data.
    pub fn write_chunks(&mut self, chunks: &[&[u8]]) -> ApiResult<u64> {
        if chunks.is_empty() {
            return self.write_block(&[], false);
        }
        if chunks.len() == 1 {
            return self.write_block(chunks[0], false);
        }
        let total: usize = chunks.iter().map(|c| c.len()).sum();
        let mut bids = Vec::with_capacity(chunks.len());
        for c in chunks {
            bids.push(self.write_block(c, false)?);
        }
        let mut level = 1u8;
        while bids.len() > 1 || level == 1 {
            let mut next = Vec::new();
            for part in bids.chunks(XBLOCK_MAX) {
                let mut x = vec![0u8; 8 + part.len() * 8];
                x[0] = 0x01; // btype: XBLOCK / XXBLOCK
                x[1] = level;
                wr16(&mut x, part.len() as u16, 2);
                wr32(&mut x, total as u32, 4); // lcbTotal: bytes of the whole stream
                for (k, b) in part.iter().enumerate() {
                    wr64(&mut x, *b, 8 + k * 8);
                }
                next.push(self.write_block(&x, true)?);
            }
            bids = next;
            level += 1;
            if level > 2 && bids.len() > 1 {
                return Err(ApiError::msg("Value too big for an Outlook data file"));
            }
        }
        Ok(bids[0])
    }

    /// Write a subnode tree; returns its block id (0 without subnodes).
    pub fn write_subnodes(&mut self, entries: &mut [SubEntry]) -> ApiResult<u64> {
        if entries.is_empty() {
            return Ok(0);
        }
        entries.sort_by_key(|e| e.nid);
        let mut leaves = Vec::new();
        for part in entries.chunks(SLBLOCK_MAX) {
            let mut b = vec![0u8; 8 + part.len() * 24];
            b[0] = 0x02; // btype: SLBLOCK
            wr16(&mut b, part.len() as u16, 2);
            for (k, e) in part.iter().enumerate() {
                wr64(&mut b, e.nid as u64, 8 + k * 24);
                wr64(&mut b, e.bid_data, 16 + k * 24);
                wr64(&mut b, e.bid_sub, 24 + k * 24);
            }
            leaves.push((part[0].nid, self.write_block(&b, true)?));
        }
        if leaves.len() == 1 {
            return Ok(leaves[0].1);
        }
        if leaves.len() > SIBLOCK_MAX {
            return Err(ApiError::msg("Too many attachments or values in one item"));
        }
        let mut b = vec![0u8; 8 + leaves.len() * 16];
        b[0] = 0x02; // SIBLOCK
        b[1] = 1;
        wr16(&mut b, leaves.len() as u16, 2);
        for (k, (nid, bid)) in leaves.iter().enumerate() {
            wr64(&mut b, *nid as u64, 8 + k * 16);
            wr64(&mut b, *bid, 16 + k * 16);
        }
        self.write_block(&b, true)
    }

    /// Enter a node into the node B-tree.
    pub fn add_node(&mut self, nid: u32, parent: u32, bid_data: u64, bid_sub: u64) {
        self.nbt.push((nid, bid_data, bid_sub, parent));
    }

    /// Fill in a page trailer: type, signature, CRC of the 496 data bytes, id.
    fn trailer(p: &mut [u8], kind: u8, ib: u64, bid: u64) {
        p[PAGE_DATA] = kind;
        p[PAGE_DATA + 1] = kind;
        let signed = kind == PT_BBT || kind == PT_NBT || kind == PT_DL;
        wr16(p, if signed { compute_sig(ib, bid) } else { 0 }, PAGE_DATA + 2);
        let crc = crc32(&p[..PAGE_DATA]);
        wr32(p, crc, PAGE_DATA + 4);
        wr64(p, bid, PAGE_DATA + 8);
    }

    /// Write one B-tree page (512 bytes, 512-aligned). Returns (bid, ib).
    fn write_page(&mut self, kind: u8, entries: &[Vec<u8>], cb: usize, level: u8) -> ApiResult<(u64, u64)> {
        let ib = self.alloc(PAGE_SIZE, PAGE_SIZE);
        let bid = self.bid_next_p;
        self.bid_next_p += 1;
        let mut p = vec![0u8; PAGE_SIZE as usize];
        for (i, e) in entries.iter().enumerate() {
            p[i * cb..i * cb + e.len()].copy_from_slice(e);
        }
        p[488] = entries.len() as u8;
        p[489] = (488 / cb) as u8;
        p[490] = cb as u8;
        p[491] = level;
        Self::trailer(&mut p, kind, ib, bid);
        self.write_at(&p, ib)?;
        Ok((bid, ib))
    }

    /// Build a B-tree bottom-up from sorted leaf entries (key, encoded entry).
    fn write_tree(&mut self, kind: u8, leaves: Vec<(u64, Vec<u8>)>, cb_leaf: usize) -> ApiResult<(u64, u64)> {
        if leaves.is_empty() {
            return self.write_page(kind, &[], cb_leaf, 0);
        }
        let per = 488 / cb_leaf;
        let mut refs = Vec::new();
        for part in leaves.chunks(per) {
            let entries: Vec<Vec<u8>> = part.iter().map(|(_, e)| e.clone()).collect();
            let (bid, ib) = self.write_page(kind, &entries, cb_leaf, 0)?;
            refs.push((part[0].0, bid, ib));
        }
        // Intermediate levels: BTENTRY = key, bid, ib (24 bytes, 20 per page).
        let mut level = 0u8;
        while refs.len() > 1 {
            level += 1;
            let mut next = Vec::new();
            for part in refs.chunks(20) {
                let entries: Vec<Vec<u8>> = part
                    .iter()
                    .map(|(key, bid, ib)| {
                        let mut e = vec![0u8; 24];
                        wr64(&mut e, *key, 0);
                        wr64(&mut e, *bid, 8);
                        wr64(&mut e, *ib, 16);
                        e
                    })
                    .collect();
                let (bid, ib) = self.write_page(kind, &entries, 24, level)?;
                next.push((part[0].0, bid, ib));
            }
            refs = next;
        }
        Ok((refs[0].1, refs[0].2))
    }

    /// Write both B-trees, the maps, the density list and the header.
    /// `template`: header of the template file (fields are copied from it);
    /// `rgnid`: next NID index per NID type (32 entries).
    pub fn finish(mut self, template: &[u8], rgnid: &[u32; 32]) -> ApiResult<u64> {
        let mut nbt = std::mem::take(&mut self.nbt);
        nbt.sort_by_key(|e| e.0);
        if nbt.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(ApiError::msg("A node was written twice"));
        }
        let leaves: Vec<(u64, Vec<u8>)> = nbt
            .iter()
            .map(|&(nid, data, sub, parent)| {
                let mut e = vec![0u8; 32];
                wr64(&mut e, nid as u64, 0);
                wr64(&mut e, data, 8);
                wr64(&mut e, sub, 16);
                wr32(&mut e, parent, 24);
                (nid as u64, e)
            })
            .collect();
        let (nbt_bid, nbt_ib) = self.write_tree(PT_NBT, leaves, 32)?;
        // The BBT lists blocks only; ids were handed out in increasing order.
        let blocks: Vec<(u64, Vec<u8>)> = std::mem::take(&mut self.bbt)
            .iter()
            .map(|&(bid, ib, cb)| {
                let mut e = vec![0u8; 24];
                wr64(&mut e, bid, 0);
                wr64(&mut e, ib, 8);
                wr16(&mut e, cb, 16);
                wr16(&mut e, 2, 18); // cRef, as Outlook writes it
                (bid, e)
            })
            .collect();
        let (bbt_bid, bbt_ib) = self.write_tree(PT_BBT, blocks, 24)?;
        // Grow the file to the end of the last AMap region, like Outlook.
        let regions = self.bitmaps.len();
        let eof = AMAP_FIRST + regions as u64 * AMAP_RANGE;
        self.file.set_len(eof)?;
        let mut free = 0u64;
        for r in 0..regions {
            let base = AMAP_FIRST + r as u64 * AMAP_RANGE;
            let bits = self.bitmaps[r];
            let mut p = vec![0u8; PAGE_SIZE as usize];
            p[..PAGE_DATA].copy_from_slice(&bits);
            Self::trailer(&mut p, PT_AMAP, base, base);
            self.write_at(&p, base)?;
            free += bits.iter().map(|b| b.count_zeros() as u64 * 64).sum::<u64>();
            let mut at = base + PAGE_SIZE;
            if r % PMAP_EVERY == 0 {
                // PMap: deprecated, all pages "in use".
                let mut pm = vec![0xffu8; PAGE_SIZE as usize];
                Self::trailer(&mut pm, PT_PMAP, at, at);
                self.write_at(&pm, at)?;
                at += PAGE_SIZE;
                if r >= FMAP_FIRST && (r - FMAP_FIRST).is_multiple_of(FMAP_EVERY) {
                    // Each byte: longest run of free slots in one of the following AMaps.
                    let mut fm = vec![0u8; PAGE_SIZE as usize];
                    for (k, b) in fm.iter_mut().take(PAGE_DATA).enumerate() {
                        *b = if r + k < regions { longest_free(&self.bitmaps[r + k]) } else { 0xff };
                    }
                    Self::trailer(&mut fm, PT_FMAP, at, at);
                    self.write_at(&fm, at)?;
                    at += PAGE_SIZE;
                }
                if r >= FPMAP_FIRST && (r - FPMAP_FIRST).is_multiple_of(FPMAP_EVERY) {
                    let mut fp = vec![0xffu8; PAGE_SIZE as usize];
                    Self::trailer(&mut fp, PT_FPMAP, at, at);
                    self.write_at(&fp, at)?;
                }
            }
        }
        // Density list: empty; Outlook fills it in on first use.
        let mut dl = vec![0u8; PAGE_SIZE as usize];
        wr32(&mut dl, regions as u32 - 1, 4); // current AMap page
        let dl_bid = self.bid_next_p;
        Self::trailer(&mut dl, PT_DL, DLIST_OFFSET, dl_bid);
        self.write_at(&dl, DLIST_OFFSET)?;
        // Header.
        let mut hd = template[..HEADER_SIZE].to_vec();
        wr64(&mut hd, self.bid_next_p, h::BID_NEXT_P);
        let unique = rd32(template, h::UNIQUE).wrapping_add(1);
        wr32(&mut hd, unique, h::UNIQUE);
        for (i, v) in rgnid.iter().enumerate() {
            wr32(&mut hd, *v, h::RGNID + i * 4);
        }
        wr64(&mut hd, eof, h::FILE_EOF);
        wr64(&mut hd, AMAP_FIRST + (regions as u64 - 1) * AMAP_RANGE, h::AMAP_LAST);
        wr64(&mut hd, free, h::AMAP_FREE);
        wr64(&mut hd, 0, h::PMAP_FREE);
        wr64(&mut hd, nbt_bid, h::NBT_BID);
        wr64(&mut hd, nbt_ib, h::NBT_IB);
        wr64(&mut hd, bbt_bid, h::BBT_BID);
        wr64(&mut hd, bbt_ib, h::BBT_IB);
        hd[h::AMAP_VALID] = 0x02; // VALID_AMAP2
        hd[h::RGB_FM..h::RGB_FM + 128].fill(0xff); // deprecated: must be 0xFF
        hd[h::RGB_FP..h::RGB_FP + 128].fill(0xff);
        hd[h::SENTINEL] = 0x80;
        hd[h::CRYPT] = 0; // NDB_CRYPT_NONE
        wr64(&mut hd, self.bid_next_b, h::BID_NEXT_B);
        let partial = crc32(&hd[8..8 + 471]);
        wr32(&mut hd, partial, h::CRC_PARTIAL);
        let full = crc32(&hd[8..8 + 516]);
        wr32(&mut hd, full, h::CRC_FULL);
        self.write_at(&hd, 0)?;
        self.file.sync_all()?;
        Ok(eof)
    }
}

/// Longest run of free 64-byte slots in an AMap, at most 255 (for the FMap).
fn longest_free(bits: &[u8; PAGE_DATA]) -> u8 {
    let (mut best, mut run) = (0u32, 0u32);
    for byte in bits {
        for k in 0..8 {
            if byte & (0x80 >> k) != 0 {
                run = 0;
            } else {
                run += 1;
                best = best.max(run);
            }
        }
    }
    best.min(255) as u8
}
