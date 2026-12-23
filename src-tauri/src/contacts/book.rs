//! The address book: contacts.json in the data folder.
//!
//! A contact: { uid, name, first, last, emails: [{type, value}], phones,
//! org, title, addresses: [{type, street, city, region, zip, country}],
//! birthday (YYYY-MM-DD), website, notes, categories, photo (small data
//! URL), collected (added automatically from sent mail), rev (ISO time of
//! the last change), deleted (tombstone for synchronisation) }.
//! Types: home, work, mobile, other.

use crate::error::{ApiError, ApiResult};
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use unicode_normalization::UnicodeNormalization;

const TYPES: [&str; 4] = ["home", "work", "mobile", "other"];
/// Deleted contacts are remembered this long (for synchronisation).
const TOMBSTONE_DAYS: i64 = 365;
const MAX_CONTACTS: usize = 50_000;
/// Largest photo kept (data URL length); bigger ones are made smaller.
pub const MAX_PHOTO: usize = 64 * 1024;

pub struct Book {
    file: PathBuf,
    data: Mutex<Option<Value>>,
}

fn now() -> String {
    super::super::mail::mime::now_iso()
}

fn st(v: &Value, max: usize) -> String {
    v.as_str().map(|s| s.replace('\0', "").trim().chars().take(max).collect()).unwrap_or_default()
}

/// Shrink a picture to at most 160 × 160 pixels (JPEG).
pub fn shrink_image(bytes: &[u8]) -> Option<String> {
    let img = image::load_from_memory(bytes).ok()?;
    let small = img.thumbnail(160, 160).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82).encode_image(&small).ok()?;
    Some(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(out)))
}

/// A photo as small data URL, or "" when it is no usable picture.
pub fn clean_photo(v: &Value) -> String {
    let Some(url) = v.as_str() else { return String::new() };
    let url: String = url.split_whitespace().collect();
    if url.is_empty() || url.len() > 20 * 1024 * 1024 {
        return String::new();
    }
    let re = regex::Regex::new(r"^data:image/(jpeg|png|gif|webp);base64,[A-Za-z0-9+/]+=*$").expect("regex");
    if !re.is_match(&url) {
        return String::new();
    }
    if url.len() <= MAX_PHOTO {
        return url;
    }
    let data = url.split_once(",").map(|(_, d)| d).unwrap_or_default();
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()
        .and_then(|b| shrink_image(&b))
        .filter(|s| s.len() <= MAX_PHOTO)
        .unwrap_or_default()
}

/// A contact in its stored form (also for data from outside).
pub fn normalize(c: &Value) -> Value {
    let typed = |x: &Value, max: usize| -> Option<Value> {
        let value = if x.is_string() { st(x, max) } else { st(&x["value"], max) };
        if value.is_empty() {
            return None;
        }
        let t = x["type"].as_str().filter(|t| TYPES.contains(t)).unwrap_or("other");
        Some(json!({ "type": t, "value": value }))
    };
    let list = |k: &str| c[k].as_array().cloned().unwrap_or_default();
    let mut seen = HashSet::new();
    let emails: Vec<Value> = list("emails")
        .iter()
        .filter_map(|x| typed(x, 320))
        .filter(|e| e["value"].as_str().unwrap_or_default().contains('@'))
        .filter(|e| seen.insert(e["value"].as_str().unwrap_or_default().to_lowercase()))
        .collect();
    let addresses: Vec<Value> = list("addresses")
        .iter()
        .filter(|a| a.is_object())
        .filter_map(|a| {
            let mut r = json!({ "type": a["type"].as_str().filter(|t| TYPES.contains(t)).unwrap_or("other") });
            let mut any = false;
            for k in ["street", "city", "region", "zip", "country"] {
                let v = st(&a[k], 500);
                any |= !v.is_empty();
                r[k] = json!(v);
            }
            any.then_some(r)
        })
        .collect();
    let uid = c["uid"].as_str().filter(|u| regex::Regex::new(r"^[A-Za-z0-9._:@-]{1,200}$").expect("regex").is_match(u));
    let birthday = c["birthday"].as_str().filter(|b| regex::Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("regex").is_match(b)).unwrap_or_default();
    let rev = c["rev"].as_str().filter(|r| chrono::DateTime::parse_from_rfc3339(r).is_ok()).map(str::to_string).unwrap_or_else(now);
    let (first, last) = (st(&c["first"], 200), st(&c["last"], 200));
    let mut name = st(&c["name"], 300);
    if name.is_empty() {
        name = [first.as_str(), last.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ");
    }
    let mut out = json!({
        "uid": uid.map(str::to_string).unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        "name": name, "first": first, "last": last, "emails": emails,
        "phones": list("phones").iter().filter_map(|x| typed(x, 320)).collect::<Vec<_>>(),
        "org": st(&c["org"], 300), "title": st(&c["title"], 300), "addresses": addresses, "birthday": birthday,
        "website": st(&c["website"], 500), "notes": st(&c["notes"], 20000),
        "categories": list("categories").iter().map(|x| st(x, 100)).filter(|x| !x.is_empty()).collect::<Vec<_>>(),
        "photo": clean_photo(&c["photo"]), "collected": crate::json::truthy(&c["collected"]), "rev": rev,
    });
    if crate::json::truthy(&c["deleted"]) {
        out["deleted"] = json!(true);
    }
    out
}

fn tombstone(c: &mut Value) {
    c["deleted"] = json!(true);
    c["rev"] = json!(now());
    for k in ["emails", "phones", "addresses"] {
        c[k] = json!([]);
    }
    c["notes"] = json!("");
    c["photo"] = json!("");
}

fn alive(c: &Value) -> bool {
    !crate::json::truthy(&c["deleted"])
}

fn emails_of(c: &Value) -> impl Iterator<Item = String> + '_ {
    c["emails"].as_array().into_iter().flatten().filter_map(|e| e["value"].as_str()).map(str::to_lowercase)
}

/// Name for comparisons: no accents, no punctuation, words sorted.
pub fn name_key(name: &str) -> String {
    let s: String = name.nfd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).collect::<String>().to_lowercase();
    let s: String = s.chars().map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' }).collect();
    let mut words: Vec<&str> = s.split_whitespace().collect();
    words.sort_unstable();
    words.join(" ")
}

/// Last nine digits of a phone number ("" when too short).
pub fn phone_key(phone: &str) -> String {
    let d: String = phone.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
    let d = d.strip_prefix('+').map_or(d.clone(), |r| format!("00{r}"));
    if d.trim_start_matches('0').len() < 6 {
        return String::new();
    }
    d.chars().rev().take(9).collect::<Vec<_>>().into_iter().rev().collect()
}

fn pair_key(a: &str, b: &str) -> String {
    if a < b { format!("{a}|{b}") } else { format!("{b}|{a}") }
}

impl Book {
    pub fn new(dir: PathBuf) -> Self {
        Self { file: dir.join("contacts.json"), data: Mutex::new(None) }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Value) -> T) -> T {
        let mut guard = self.data.lock();
        let data = guard.get_or_insert_with(|| {
            let raw: Value = std::fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            let contacts: Vec<Value> = raw["contacts"].as_array().into_iter().flatten().take(MAX_CONTACTS).map(normalize).collect();
            let distinct: Vec<Value> = raw["distinct"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p.as_str().is_some_and(|p| p.len() <= 401))
                .take(10_000)
                .cloned()
                .collect();
            json!({ "contacts": contacts, "distinct": distinct })
        });
        f(data)
    }

    fn save(&self, data: &mut Value) -> ApiResult<()> {
        let limit = crate::json::now_ms() - TOMBSTONE_DAYS * 86_400_000;
        if let Some(list) = data["contacts"].as_array_mut() {
            list.retain(|c| alive(c) || super::super::mail::mime::ms_from_iso(c["rev"].as_str().unwrap_or_default()) >= limit);
        }
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::store::write_atomic(&self.file, &serde_json::to_vec_pretty(data)?)?;
        Ok(())
    }

    fn change<T>(&self, f: impl FnOnce(&mut Value) -> ApiResult<T>) -> ApiResult<T> {
        self.with(|d| {
            let r = f(d)?;
            self.save(d)?;
            Ok(r)
        })
    }

    /// Living contacts, sorted by last name (else name, else address).
    pub fn list(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self.with(|d| d["contacts"].as_array().into_iter().flatten().filter(|c| alive(c)).cloned().collect());
        let key = |c: &Value| {
            [&c["last"], &c["name"], &c["emails"][0]["value"]].iter().filter_map(|v| v.as_str()).find(|s| !s.is_empty()).unwrap_or_default().to_lowercase()
        };
        out.sort_by_cached_key(key);
        out
    }

    /// All contacts including tombstones (synchronisation).
    pub fn all(&self) -> Vec<Value> {
        self.with(|d| d["contacts"].as_array().cloned().unwrap_or_default())
    }

    pub fn save_contact(&self, contact: &Value) -> ApiResult<Value> {
        let mut c = normalize(&crate::json::merge(contact, &json!({ "rev": now(), "deleted": false })));
        if c["name"] == "" && c["emails"] == json!([]) && c["phones"] == json!([]) && c["org"] == "" {
            return Err(ApiError::new("A contact needs a name, an address or a phone number.", "CONTACT_EMPTY"));
        }
        c["collected"] = json!(false);
        self.change(|d| {
            let list = d["contacts"].as_array_mut().expect("array");
            match list.iter_mut().find(|x| x["uid"] == c["uid"]) {
                Some(x) => *x = c.clone(),
                None => {
                    if list.len() >= MAX_CONTACTS {
                        return Err(ApiError::msg("Too many contacts"));
                    }
                    list.push(c.clone());
                }
            }
            Ok(c.clone())
        })
    }

    pub fn delete(&self, uids: &[String]) -> ApiResult<()> {
        self.change(|d| {
            for c in d["contacts"].as_array_mut().expect("array") {
                if uids.iter().any(|u| c["uid"] == *u) {
                    tombstone(c);
                }
            }
            Ok(())
        })
    }

    pub fn by_email(&self, address: &str) -> Value {
        let a = address.trim().to_lowercase();
        if a.is_empty() {
            return Value::Null;
        }
        self.with(|d| d["contacts"].as_array().into_iter().flatten().find(|c| alive(c) && emails_of(c).any(|e| e == a)).cloned().unwrap_or(Value::Null))
    }

    /// Domains of all addresses (phishing hint: "known").
    pub fn domains(&self) -> HashSet<String> {
        self.with(|d| {
            d["contacts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| alive(c))
                .flat_map(|c| emails_of(c).filter_map(|e| e.rsplit_once('@').map(|(_, d)| d.to_string())).collect::<Vec<_>>())
                .collect()
        })
    }

    /// Addresses for the composer: names or addresses starting with the text.
    pub fn suggest(&self, text: &str, limit: usize) -> Vec<Value> {
        let q = text.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let starts = |v: &Value| {
            let t = v.as_str().unwrap_or_default().to_lowercase();
            t.starts_with(&q) || t.split(|c: char| c.is_whitespace() || ".@_-".contains(c)).any(|w| w.starts_with(&q))
        };
        let mut list = self.list();
        list.sort_by_key(|c| crate::json::truthy(&c["collected"]));
        let mut out = Vec::new();
        for c in &list {
            let name_hit = ["name", "first", "last", "org"].iter().any(|k| starts(&c[*k]));
            for e in c["emails"].as_array().into_iter().flatten() {
                if name_hit || starts(&e["value"]) {
                    out.push(json!({ "name": c["name"], "address": e["value"] }));
                }
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    /// Add people one wrote to; returns how many were new.
    pub fn collect(&self, people: &[(String, String)]) -> ApiResult<usize> {
        let re = regex::Regex::new(r"^[^\s@]+@[^\s@]+$").expect("regex");
        self.change(|d| {
            let mut added = 0;
            for (name, address) in people {
                let address: String = address.chars().take(320).collect();
                let known = d["contacts"].as_array().into_iter().flatten().any(|c| alive(c) && emails_of(c).any(|e| e == address.to_lowercase()));
                if !re.is_match(&address) || known {
                    continue;
                }
                let list = d["contacts"].as_array_mut().expect("array");
                if list.len() >= MAX_CONTACTS {
                    break;
                }
                list.push(normalize(&json!({ "name": name, "emails": [{ "type": "other", "value": address }], "collected": true })));
                added += 1;
            }
            Ok(added)
        })
    }

    /// Import: new contacts are added, known ones (same uid or address)
    /// get what they lack. { added, updated }.
    pub fn import(&self, contacts: &[Value]) -> ApiResult<Value> {
        self.change(|d| {
            let (mut added, mut updated) = (0, 0);
            for raw in contacts {
                let mut c = normalize(raw);
                if c["name"] == "" && c["emails"] == json!([]) && c["phones"] == json!([]) {
                    continue;
                }
                let addr: HashSet<String> = emails_of(&c).collect();
                let list = d["contacts"].as_array_mut().expect("array");
                let existing = list.iter_mut().find(|x| alive(x) && (x["uid"] == c["uid"] || emails_of(x).any(|e| addr.contains(&e))));
                let Some(x) = existing else {
                    if list.iter().any(|x| x["uid"] == c["uid"]) {
                        c["uid"] = json!(uuid::Uuid::new_v4().to_string());
                    }
                    if list.len() >= MAX_CONTACTS {
                        break;
                    }
                    c["collected"] = json!(false);
                    c["rev"] = json!(now());
                    list.push(c);
                    added += 1;
                    continue;
                };
                let mut changed = false;
                for k in ["name", "first", "last", "org", "title", "birthday", "website", "notes", "photo"] {
                    if x[k] == "" && c[k] != "" {
                        x[k] = c[k].clone();
                        changed = true;
                    }
                }
                for k in ["emails", "phones"] {
                    let have: HashSet<String> = x[k].as_array().into_iter().flatten().filter_map(|v| v["value"].as_str()).map(str::to_lowercase).collect();
                    for v in c[k].as_array().into_iter().flatten() {
                        if !have.contains(&v["value"].as_str().unwrap_or_default().to_lowercase()) {
                            x[k].as_array_mut().expect("array").push(v.clone());
                            changed = true;
                        }
                    }
                }
                if x["addresses"] == json!([]) && c["addresses"] != json!([]) {
                    x["addresses"] = c["addresses"].clone();
                    changed = true;
                }
                for cat in c["categories"].as_array().into_iter().flatten() {
                    if !x["categories"].as_array().is_some_and(|a| a.contains(cat)) {
                        x["categories"].as_array_mut().expect("array").push(cat.clone());
                        changed = true;
                    }
                }
                if crate::json::truthy(&x["collected"]) {
                    x["collected"] = json!(false);
                    changed = true;
                }
                if changed {
                    x["rev"] = json!(now());
                    updated += 1;
                }
            }
            Ok(json!({ "added": added, "updated": updated }))
        })
    }

    /// Take over newer versions from another installation (by uid and rev).
    pub fn merge_remote(&self, remote: &[Value]) -> ApiResult<bool> {
        self.change(|d| {
            let mut changed = false;
            for raw in remote {
                let Some(uid) = raw["uid"].as_str() else { continue };
                let c = normalize(raw);
                if c["uid"] != uid {
                    continue;
                }
                let list = d["contacts"].as_array_mut().expect("array");
                match list.iter_mut().find(|x| x["uid"] == uid) {
                    None => {
                        list.push(c);
                        changed = true;
                    }
                    Some(mine) => {
                        let ms = |v: &Value| super::super::mail::mime::ms_from_iso(v["rev"].as_str().unwrap_or_default());
                        if ms(&c) > ms(mine) {
                            *mine = c;
                            changed = true;
                        }
                    }
                }
            }
            Ok(changed)
        })
    }

    /// Change single contacts in place (two-way synchronisation).
    pub fn update(&self, f: impl FnOnce(&mut Vec<Value>) -> bool) -> ApiResult<()> {
        self.with(|d| {
            let list = d["contacts"].as_array_mut().expect("array");
            if f(list) { self.save(d) } else { Ok(()) }
        })
    }

    /// Photos by address (message list, reader).
    pub fn photos(&self) -> Value {
        let mut out = serde_json::Map::new();
        for c in self.list() {
            if c["photo"] == "" {
                continue;
            }
            for e in emails_of(&c) {
                out.insert(e, c["photo"].clone());
            }
        }
        Value::Object(out)
    }

    /// Groups of contacts that are probably the same person.
    pub fn duplicates(&self) -> Vec<Value> {
        let people = self.list();
        let distinct: HashSet<String> = self.with(|d| d["distinct"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect());
        let uids: Vec<String> = people.iter().map(|c| c["uid"].as_str().unwrap_or_default().to_string()).collect();
        let mut parent: Vec<usize> = (0..people.len()).collect();
        fn find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        let mut reasons: HashMap<String, HashSet<&'static str>> = HashMap::new();
        let mut link = |p: &mut Vec<usize>, a: usize, b: usize, why: &'static str| {
            let k = pair_key(&uids[a], &uids[b]);
            if a == b || distinct.contains(&k) {
                return;
            }
            let (ra, rb) = (find(p, a), find(p, b));
            p[ra] = rb;
            reasons.entry(k).or_default().insert(why);
        };
        let keyed = |keys: &dyn Fn(&Value) -> Vec<String>| -> Vec<(usize, usize)> {
            let mut seen: HashMap<String, usize> = HashMap::new();
            let mut pairs = Vec::new();
            for (i, c) in people.iter().enumerate() {
                let ks: HashSet<String> = keys(c).into_iter().filter(|k| !k.is_empty()).collect();
                for k in ks {
                    match seen.get(&k) {
                        Some(&j) => pairs.push((j, i)),
                        None => {
                            seen.insert(k, i);
                        }
                    }
                }
            }
            pairs
        };
        for (a, b) in keyed(&|c| emails_of(c).collect()) {
            link(&mut parent, a, b, "email");
        }
        for (a, b) in keyed(&|c| c["phones"].as_array().into_iter().flatten().map(|p| phone_key(p["value"].as_str().unwrap_or_default())).collect()) {
            link(&mut parent, a, b, "phone");
        }
        for (a, b) in keyed(&|c| {
            let n = name_key(c["name"].as_str().unwrap_or_default());
            if n.contains(' ') || n.chars().count() >= 4 { vec![n] } else { vec![] }
        }) {
            link(&mut parent, a, b, "name");
        }
        // Names that differ by one letter ("Meier" / "Meyer").
        let mut by_letter: HashMap<char, Vec<(usize, String)>> = HashMap::new();
        for (i, c) in people.iter().enumerate() {
            let k = name_key(c["name"].as_str().unwrap_or_default());
            if k.contains(' ') && k.chars().count() >= 8 {
                by_letter.entry(k.chars().next().unwrap_or(' ')).or_default().push((i, k));
            }
        }
        for group in by_letter.values().filter(|g| g.len() <= 3000) {
            for i in 0..group.len() {
                for j in i + 1..group.len() {
                    if group[i].1 != group[j].1 && crate::mail::checks::distance(&group[i].1, &group[j].1, 1) <= 1 {
                        link(&mut parent, group[i].0, group[j].0, "name");
                    }
                }
            }
        }
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..people.len() {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(i);
        }
        let mut out: Vec<(usize, Value)> = groups
            .into_values()
            .filter(|g| g.len() > 1)
            .map(|g| {
                let mut why = HashSet::new();
                for i in 0..g.len() {
                    for j in i + 1..g.len() {
                        if let Some(r) = reasons.get(&pair_key(&uids[g[i]], &uids[g[j]])) {
                            why.extend(r.iter().copied());
                        }
                    }
                }
                let list: Vec<&str> = ["email", "phone", "name"].into_iter().filter(|r| why.contains(r)).collect();
                (g[0], json!({ "uids": g.iter().map(|&i| &uids[i]).collect::<Vec<_>>(), "reasons": list }))
            })
            .collect();
        out.sort_by_key(|(first, _)| *first);
        out.into_iter().map(|(_, v)| v).collect()
    }

    /// "Not the same person": never offered as duplicates again.
    pub fn mark_distinct(&self, uids: &[String]) -> ApiResult<()> {
        self.change(|d| {
            let mut set: Vec<String> = d["distinct"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect();
            let ids: Vec<&String> = uids.iter().filter(|u| u.len() <= 200).collect();
            for i in 0..ids.len() {
                for j in i + 1..ids.len() {
                    let k = pair_key(ids[i], ids[j]);
                    if !set.contains(&k) {
                        set.push(k);
                    }
                }
            }
            let skip = set.len().saturating_sub(10_000);
            d["distinct"] = json!(set[skip..]);
            Ok(())
        })
    }

    /// Merge contacts into the first; `choice` names for single fields the
    /// contact whose value is kept.
    pub fn merge(&self, uids: &[String], choice: &Value) -> ApiResult<Value> {
        self.change(|d| {
            let list = d["contacts"].as_array_mut().expect("array");
            let parts: Vec<Value> = uids.iter().filter_map(|u| list.iter().find(|c| c["uid"] == *u && alive(c)).cloned()).collect();
            if parts.len() < 2 {
                return Err(ApiError::new("Nothing to merge", "NOTHING_TO_MERGE"));
            }
            let mut merged = parts[0].clone();
            for k in ["name", "first", "last", "org", "title", "birthday", "website", "photo"] {
                let chosen = parts.iter().find(|c| c["uid"] == choice[k]);
                merged[k] = match chosen {
                    Some(c) => c[k].clone(),
                    None => parts.iter().find(|c| c[k] != "").map_or(json!(""), |c| c[k].clone()),
                };
            }
            let union = |k: &str, key: &dyn Fn(&Value) -> String| {
                let mut seen = HashSet::new();
                parts.iter().flat_map(|c| c[k].as_array().cloned().unwrap_or_default()).filter(|x| seen.insert(key(x))).collect::<Vec<_>>()
            };
            merged["emails"] = json!(union("emails", &|e| e["value"].as_str().unwrap_or_default().to_lowercase()));
            merged["phones"] = json!(union("phones", &|p| {
                let v = p["value"].as_str().unwrap_or_default();
                Some(phone_key(v)).filter(|k| !k.is_empty()).unwrap_or_else(|| v.to_string())
            }));
            merged["addresses"] = json!(union("addresses", &|a| {
                ["street", "zip", "city", "country"].iter().map(|k| a[*k].as_str().unwrap_or_default()).collect::<Vec<_>>().join("|").to_lowercase()
            }));
            merged["categories"] = json!(union("categories", &|x| x.as_str().unwrap_or_default().to_lowercase()));
            let mut notes: Vec<&str> = Vec::new();
            for n in parts.iter().filter_map(|c| c["notes"].as_str()).filter(|n| !n.is_empty()) {
                if !notes.contains(&n) {
                    notes.push(n);
                }
            }
            merged["notes"] = json!(notes.join("\n\n").chars().take(20000).collect::<String>());
            let collected = parts.iter().all(|c| crate::json::truthy(&c["collected"]));
            merged["rev"] = json!(now());
            let mut result = normalize(&merged);
            result["collected"] = json!(collected);
            for c in list.iter_mut() {
                if c["uid"] == parts[0]["uid"] {
                    *c = result.clone();
                } else if parts[1..].iter().any(|p| p["uid"] == c["uid"]) {
                    tombstone(c);
                }
            }
            Ok(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book() {
        let dir = std::env::temp_dir().join(format!("mails-book-{}", uuid::Uuid::new_v4()));
        let b = Book::new(dir.clone());
        b.save_contact(&json!({ "name": "Jörg Meier", "emails": [{ "value": "j@m.de" }] })).unwrap();
        b.save_contact(&json!({ "name": "Jörg Meyer", "phones": [{ "value": "+49 170 1234567" }] })).unwrap();
        b.import(&[json!({ "name": "J. M.", "emails": [{ "value": "J@M.de" }], "phones": [{ "value": "0170 1234567" }] })]).unwrap();
        assert_eq!(b.list().len(), 2);
        assert_eq!(b.suggest("jö", 8).len(), 1);
        let d = b.duplicates();
        assert_eq!(d.len(), 1);
        let uids: Vec<String> = d[0]["uids"].as_array().unwrap().iter().map(|u| u.as_str().unwrap().to_string()).collect();
        b.merge(&uids, &json!({})).unwrap();
        assert_eq!(b.list().len(), 1);
        assert_eq!(b.collect(&[("X".into(), "x@y.z".into()), ("".into(), "j@m.de".into())]).unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
