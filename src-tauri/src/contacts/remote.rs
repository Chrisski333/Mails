//! Two-way synchronisation of the address book with the address book of an
//! account: CardDAV (iCloud, Nextcloud, Fastmail, …), Google People API and
//! Microsoft Graph.
//!
//! Per linked account a state file (`contacts-links/<account>.json`) keeps
//! for every linked contact { id, etag, hash }: the server entry, its
//! version, and a fingerprint of the contact at the last synchronisation.
//! With that each side's changes are found:
//!
//! * changed here only → sent to the server; changed there only → taken;
//! * changed on both sides → the newer one wins (server time vs. `rev`);
//! * deleted on one side and unchanged on the other → deleted there too;
//! * new on the server → linked to a contact with the same address, else
//!   added; new here (not collected automatically) → created there.
//!
//! A server that suddenly lost most linked contacts is not trusted:
//! nothing is changed (CONTACTS_MASS_DELETE).

use super::book::{Book, normalize};
use super::vcard;
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const GOOGLE_RW_SCOPE: &str = "https://www.googleapis.com/auth/contacts openid email";
pub const MICROSOFT_RW_SCOPE: &str = "https://graph.microsoft.com/Contacts.ReadWrite offline_access openid email";
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PAGES: usize = 50;
const FIELDS: [&str; 11] = ["name", "first", "last", "emails", "phones", "org", "title", "addresses", "birthday", "website", "notes"];

/* ------------------------------------------------------------------ */
/* State                                                               */
/* ------------------------------------------------------------------ */

fn state_file(dir: &Path, account: &str) -> ApiResult<PathBuf> {
    if !crate::json::valid_id_str(account) {
        return Err(ApiError::msg("Invalid account id"));
    }
    Ok(dir.join("contacts-links").join(format!("{account}.json")))
}

fn load_state(dir: &Path, account: &str) -> serde_json::Map<String, Value> {
    state_file(dir, account)
        .ok()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["items"].as_object().cloned())
        .unwrap_or_default()
}

fn save_state(dir: &Path, account: &str, items: &serde_json::Map<String, Value>) -> ApiResult<()> {
    let f = state_file(dir, account)?;
    std::fs::create_dir_all(f.parent().expect("parent"))?;
    crate::store::write_atomic(&f, &serde_json::to_vec(&json!({ "items": items }))?)?;
    Ok(())
}

/// Forget the synchronisation state of an account (link removed).
pub fn forget(dir: &Path, account: &str) {
    if let Ok(f) = state_file(dir, account) {
        let _ = std::fs::remove_file(f);
    }
}

/// What both sides compare: the fields both can store.
pub fn fingerprint(c: &Value, with_photo: bool) -> String {
    let v = |x: &Value| x.as_str().unwrap_or_default().trim().to_string();
    let sorted = |k: &str, f: &dyn Fn(&Value) -> String| {
        let mut l: Vec<String> = c[k].as_array().into_iter().flatten().map(f).collect();
        l.sort();
        l
    };
    let data = json!({
        "name": v(&c["name"]), "first": v(&c["first"]), "last": v(&c["last"]), "org": v(&c["org"]), "title": v(&c["title"]),
        "birthday": v(&c["birthday"]), "website": v(&c["website"]), "notes": v(&c["notes"]).replace("\r\n", "\n"),
        "emails": sorted("emails", &|e| v(&e["value"]).to_lowercase()),
        "phones": sorted("phones", &|p| v(&p["value"]).chars().filter(|c| !" ()/.-".contains(*c)).collect()),
        "addresses": sorted("addresses", &|a| ["street", "city", "region", "zip", "country"].iter().map(|k| v(&a[*k])).collect::<Vec<_>>().join("|")),
        "photo": if with_photo { hex(&sha2::Sha256::digest(c["photo"].as_str().unwrap_or_default())) } else { String::new() },
    });
    hex(&sha2::Sha256::digest(data.to_string()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/* ------------------------------------------------------------------ */
/* HTTP and XML                                                        */
/* ------------------------------------------------------------------ */

fn http_error(e: reqwest::Error) -> ApiError {
    ApiError::new(format!("The address book could not be reached ({e})."), "CONNECT").var("detail", e.to_string())
}

async fn request(rb: reqwest::RequestBuilder, url: &str) -> ApiResult<reqwest::Response> {
    if !url.to_lowercase().starts_with("https://") {
        return Err(ApiError::new("The address book needs an https:// address.", "CARDDAV_HTTPS"));
    }
    let res = rb.timeout(TIMEOUT).send().await.map_err(http_error)?;
    if matches!(res.status().as_u16(), 401 | 403) {
        return Err(ApiError::new("The server refused access to the address book.", "CONTACTS_AUTH"));
    }
    Ok(res)
}

async fn check(res: reqwest::Response, what: &str) -> ApiResult<reqwest::Response> {
    let s = res.status().as_u16();
    if res.status().is_success() || s == 207 {
        return Ok(res);
    }
    let text: String = res.text().await.unwrap_or_default().chars().take(300).collect();
    Err(ApiError::new(format!("{what}: the server answered {s}. {text}"), "CONTACTS_SERVER").var("detail", format!("{s}")))
}

/// Text of an XML element (entities, CDATA).
pub fn xml_text(s: &str) -> String {
    let s = regex::Regex::new(r"(?s)<!\[CDATA\[(.*?)\]\]>").expect("regex").replace_all(s, "$1").to_string();
    let s = s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'");
    let num = regex::Regex::new(r"&#(x[0-9a-fA-F]+|\d+);").expect("regex");
    let s = num
        .replace_all(&s, |c: &regex::Captures| {
            let n = &c[1];
            let code = if let Some(h) = n.strip_prefix('x') { u32::from_str_radix(h, 16) } else { n.parse() };
            code.ok().and_then(char::from_u32).map(String::from).unwrap_or_default()
        })
        .to_string();
    s.replace("&amp;", "&")
}

/// Contents of all elements with this local name (any namespace prefix).
pub fn elements(xml: &str, name: &str) -> Vec<String> {
    let re = regex::Regex::new(&format!(r"(?s)<(?:[A-Za-z0-9_-]+:)?{name}(?:\s[^>]*)?>(.*?)</(?:[A-Za-z0-9_-]+:)?{name}>")).expect("regex");
    re.captures_iter(xml).map(|c| c[1].to_string()).collect()
}

fn join(base: &str, href: &str) -> String {
    url::Url::parse(base).ok().and_then(|b| b.join(href.trim()).ok()).map(|u| u.to_string()).unwrap_or_else(|| href.to_string())
}

/* ------------------------------------------------------------------ */
/* Adapters                                                            */
/* ------------------------------------------------------------------ */

/// One entry on the server.
#[derive(Clone)]
pub struct Entry {
    pub id: String,
    pub etag: String,
    /// Time of the last change on the server (ms), when known.
    pub updated: Option<i64>,
    pub contact: Value,
    /// The full vCard (CardDAV), kept so fields the program does not know survive.
    pub raw: String,
}

pub enum Adapter {
    CardDav { book: String, user: String, pass: String },
    Google { token: String },
    Microsoft { token: String },
}

/// Fields the program writes into a vCard; others stay as they are.
const MANAGED: [&str; 12] = ["FN", "N", "ORG", "TITLE", "EMAIL", "TEL", "ADR", "BDAY", "URL", "NOTE", "PHOTO", "REV"];

/// The server's vCard with the program's fields replaced.
pub fn merge_vcard(remote: &str, contact: &Value) -> String {
    let unfolded = remote.replace("\r\n ", "").replace("\r\n\t", "").replace("\n ", "").replace("\n\t", "");
    let mut removed_groups = HashSet::new();
    let mut kept: Vec<(String, String)> = Vec::new();
    for line in unfolded.split(['\r', '\n']).filter(|l| !l.is_empty()) {
        let head = line.split(':').next().unwrap_or_default();
        let with_group = head.split(';').next().unwrap_or_default();
        let (group, name) = match with_group.split_once('.') {
            Some((g, n)) => (g.to_lowercase(), n.to_uppercase()),
            None => (String::new(), with_group.to_uppercase()),
        };
        if MANAGED.contains(&name.as_str()) {
            if !group.is_empty() {
                removed_groups.insert(group);
            }
            continue;
        }
        kept.push((line.to_string(), group));
    }
    let rest: Vec<String> = kept.into_iter().filter(|(_, g)| g.is_empty() || !removed_groups.contains(g)).map(|(l, _)| l).collect();
    let end = rest.iter().position(|l| l.eq_ignore_ascii_case("END:VCARD")).unwrap_or(rest.len());
    let mut c = contact.clone();
    c["rev"] = json!(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string());
    c["categories"] = json!([]);
    let ours: Vec<String> = vcard::to_vcard(&c)
        .replace("\r\n ", "")
        .split("\r\n")
        .filter(|l| {
            let u = l.to_uppercase();
            !l.is_empty() && u != "BEGIN:VCARD" && u != "END:VCARD" && !u.starts_with("VERSION:") && !u.starts_with("UID:")
        })
        .map(str::to_string)
        .collect();
    let mut out: Vec<String> = rest[..end].to_vec();
    out.extend(ours);
    out.push("END:VCARD".into());
    out.iter().map(|l| vcard::fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
}

fn rev_of(vcard: &str) -> Option<i64> {
    let m = regex::Regex::new(r"(?mi)^REV[^:]*:(\S+)").expect("regex").captures(vcard)?;
    let s = regex::Regex::new(r"^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})(\d{2})").expect("regex").replace(&m[1], "$1-$2-$3T$4:$5:$6").to_string();
    let s = if s.ends_with('Z') || s.contains('+') { s } else { format!("{s}Z") };
    chrono::DateTime::parse_from_rfc3339(&s).ok().map(|d| d.timestamp_millis())
}

fn g_type_in(t: &Value) -> &'static str {
    let t = t.as_str().unwrap_or_default().to_lowercase();
    if t.contains("mobile") {
        "mobile"
    } else if t.contains("work") {
        "work"
    } else if t.contains("home") {
        "home"
    } else {
        "other"
    }
}

fn g_type_out(t: &Value, phone: bool) -> &'static str {
    match t.as_str().unwrap_or_default() {
        "mobile" if phone => "mobile",
        "work" => "work",
        "home" => "home",
        _ => "other",
    }
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

pub fn from_google(p: &Value) -> Value {
    let n = &p["names"][0];
    let org = &p["organizations"][0];
    let b = p["birthdays"].as_array().into_iter().flatten().find(|x| x["date"].is_object()).map(|x| &x["date"]);
    let birthday = b
        .filter(|b| b["year"].as_u64().is_some())
        .map(|b| format!("{}-{:02}-{:02}", b["year"], b["month"].as_u64().unwrap_or(1), b["day"].as_u64().unwrap_or(1)))
        .unwrap_or_default();
    let list = |k: &str| p[k].as_array().cloned().unwrap_or_default();
    json!({
        "name": s(&n["displayName"]), "first": s(&n["givenName"]), "last": s(&n["familyName"]),
        "emails": list("emailAddresses").iter().map(|e| json!({ "type": g_type_in(&e["type"]), "value": e["value"] })).collect::<Vec<_>>(),
        "phones": list("phoneNumbers").iter().map(|e| json!({ "type": g_type_in(&e["type"]), "value": e["value"] })).collect::<Vec<_>>(),
        "org": s(&org["name"]), "title": s(&org["title"]),
        "addresses": list("addresses").iter().map(|a| json!({ "type": g_type_in(&a["type"]), "street": s(&a["streetAddress"]), "city": s(&a["city"]),
            "region": s(&a["region"]), "zip": s(&a["postalCode"]), "country": s(&a["country"]) })).collect::<Vec<_>>(),
        "birthday": birthday, "website": s(&p["urls"][0]["value"]), "notes": s(&p["biographies"][0]["value"]),
    })
}

pub fn to_google(c: &Value) -> Value {
    let (first, last, name) = (s(&c["first"]), s(&c["last"]), s(&c["name"]));
    let mut names = json!({ "givenName": if first.is_empty() && last.is_empty() { name.clone() } else { first.clone() }, "familyName": last });
    if first.is_empty() && c["last"] == "" {
        names["unstructuredName"] = json!(name);
    }
    let bd: Vec<u64> = s(&c["birthday"]).split('-').filter_map(|x| x.parse().ok()).collect();
    let list = |k: &str| c[k].as_array().cloned().unwrap_or_default();
    json!({
        "names": [names],
        "emailAddresses": list("emails").iter().map(|e| json!({ "value": e["value"], "type": g_type_out(&e["type"], false) })).collect::<Vec<_>>(),
        "phoneNumbers": list("phones").iter().map(|e| json!({ "value": e["value"], "type": g_type_out(&e["type"], true) })).collect::<Vec<_>>(),
        "organizations": if c["org"] != "" || c["title"] != "" { json!([{ "name": c["org"], "title": c["title"] }]) } else { json!([]) },
        "addresses": list("addresses").iter().map(|a| json!({ "type": g_type_out(&a["type"], false), "streetAddress": a["street"], "city": a["city"],
            "region": a["region"], "postalCode": a["zip"], "country": a["country"] })).collect::<Vec<_>>(),
        "birthdays": if bd.len() == 3 { json!([{ "date": { "year": bd[0], "month": bd[1], "day": bd[2] } }]) } else { json!([]) },
        "urls": if c["website"] != "" { json!([{ "value": c["website"] }]) } else { json!([]) },
        "biographies": if c["notes"] != "" { json!([{ "value": c["notes"], "contentType": "TEXT_PLAIN" }]) } else { json!([]) },
    })
}

pub fn from_graph(c: &Value) -> Value {
    let addr = |a: &Value, t: &str| -> Option<Value> {
        let any = ["street", "city", "postalCode", "countryOrRegion", "state"].iter().any(|k| a[*k].as_str().is_some_and(|v| !v.is_empty()));
        any.then(|| json!({ "type": t, "street": s(&a["street"]), "city": s(&a["city"]), "region": s(&a["state"]), "zip": s(&a["postalCode"]), "country": s(&a["countryOrRegion"]) }))
    };
    let mut phones = Vec::new();
    if let Some(m) = c["mobilePhone"].as_str().filter(|m| !m.is_empty()) {
        phones.push(json!({ "type": "mobile", "value": m }));
    }
    for (k, t) in [("homePhones", "home"), ("businessPhones", "work")] {
        for p in c[k].as_array().into_iter().flatten() {
            phones.push(json!({ "type": t, "value": p }));
        }
    }
    let addresses: Vec<Value> = [addr(&c["homeAddress"], "home"), addr(&c["businessAddress"], "work"), addr(&c["otherAddress"], "other")].into_iter().flatten().collect();
    json!({
        "name": s(&c["displayName"]), "first": s(&c["givenName"]), "last": s(&c["surname"]),
        "emails": c["emailAddresses"].as_array().into_iter().flatten().filter(|e| e["address"].as_str().is_some_and(|a| !a.is_empty()))
            .map(|e| json!({ "type": "other", "value": e["address"] })).collect::<Vec<_>>(),
        "phones": phones, "org": s(&c["companyName"]), "title": s(&c["jobTitle"]),
        "addresses": addresses,
        "birthday": s(&c["birthday"]).chars().take(10).collect::<String>(), "website": s(&c["businessHomePage"]), "notes": s(&c["personalNotes"]),
    })
}

pub fn to_graph(c: &Value) -> Value {
    let phones = c["phones"].as_array().cloned().unwrap_or_default();
    let mobile = phones.iter().position(|p| p["type"] == "mobile");
    let addresses = c["addresses"].as_array().cloned().unwrap_or_default();
    let addr = |t: &str| {
        let a = addresses.iter().find(|x| x["type"] == t).or_else(|| if t == "other" { addresses.iter().find(|x| x["type"] == "mobile") } else { None });
        a.map_or(json!({}), |a| json!({ "street": a["street"], "city": a["city"], "state": a["region"], "postalCode": a["zip"], "countryOrRegion": a["country"] }))
    };
    let or_null = |v: &Value| if v.as_str().is_some_and(|x| !x.is_empty()) { v.clone() } else { Value::Null };
    json!({
        "displayName": s(&c["name"]), "givenName": s(&c["first"]), "surname": s(&c["last"]),
        "emailAddresses": c["emails"].as_array().into_iter().flatten().take(3).map(|e| json!({ "address": e["value"], "name": if c["name"] != "" { c["name"].clone() } else { e["value"].clone() } })).collect::<Vec<_>>(),
        "mobilePhone": mobile.map_or(Value::Null, |i| phones[i]["value"].clone()),
        "homePhones": phones.iter().filter(|p| p["type"] == "home").map(|p| p["value"].clone()).collect::<Vec<_>>(),
        "businessPhones": phones.iter().enumerate().filter(|(i, p)| Some(*i) != mobile && p["type"] != "home").map(|(_, p)| p["value"].clone()).collect::<Vec<_>>(),
        "companyName": or_null(&c["org"]), "jobTitle": or_null(&c["title"]),
        "homeAddress": addr("home"), "businessAddress": addr("work"), "otherAddress": addr("other"),
        "birthday": c["birthday"].as_str().filter(|b| !b.is_empty()).map_or(Value::Null, |b| json!(format!("{b}T11:59:00Z"))),
        "businessHomePage": or_null(&c["website"]), "personalNotes": or_null(&c["notes"]),
    })
}

fn conflict() -> ApiError {
    ApiError::new("Changed on the server meanwhile", "CONFLICT")
}

impl Adapter {
    fn photos(&self) -> bool {
        matches!(self, Adapter::CardDav { .. })
    }

    fn client() -> reqwest::Client {
        crate::net::client()
    }

    fn basic(user: &str, pass: &str) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
    }

    async fn etag_of(&self, href: &str) -> ApiResult<String> {
        let Adapter::CardDav { user, pass, .. } = self else { return Ok(String::new()) };
        let body = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#;
        let rb = Self::client()
            .request(reqwest::Method::from_bytes(b"PROPFIND").expect("method"), href)
            .header("Authorization", Self::basic(user, pass))
            .header("Depth", "0")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body);
        let text = check(request(rb, href).await?, "CardDAV").await?.text().await.map_err(http_error)?;
        Ok(xml_text(elements(&text, "getetag").first().map(|s| s.trim()).unwrap_or_default()))
    }

    pub async fn list(&self) -> ApiResult<Vec<Entry>> {
        let mut out = Vec::new();
        match self {
            Adapter::CardDav { book, user, pass } => {
                let q = r#"<?xml version="1.0" encoding="utf-8"?><card:addressbook-query xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:prop><d:getetag/><card:address-data/></d:prop></card:addressbook-query>"#;
                let rb = Self::client()
                    .request(reqwest::Method::from_bytes(b"REPORT").expect("method"), book)
                    .header("Authorization", Self::basic(user, pass))
                    .header("Depth", "1")
                    .header("Content-Type", "application/xml; charset=utf-8")
                    .body(q);
                let text = check(request(rb, book).await?, "CardDAV").await?.text().await.map_err(http_error)?;
                for resp in elements(&text, "response") {
                    let (Some(data), Some(href)) = (elements(&resp, "address-data").into_iter().next(), elements(&resp, "href").into_iter().next()) else { continue };
                    let raw = xml_text(&data);
                    let Some(c) = vcard::parse(&raw).into_iter().next() else { continue };
                    out.push(Entry {
                        id: join(book, &xml_text(&href)),
                        etag: xml_text(elements(&resp, "getetag").first().map(|s| s.trim()).unwrap_or_default()),
                        updated: rev_of(&raw),
                        contact: c,
                        raw,
                    });
                }
            }
            Adapter::Google { token } => {
                let mut page = String::new();
                for _ in 0..MAX_PAGES {
                    let mut url = "https://people.googleapis.com/v1/people/me/connections?pageSize=1000&personFields=names,emailAddresses,phoneNumbers,organizations,addresses,birthdays,urls,biographies,metadata".to_string();
                    if !page.is_empty() {
                        url.push_str(&format!("&pageToken={}", crate::mail::http::enc(&page)));
                    }
                    let data: Value = check(request(Self::client().get(&url).bearer_auth(token), &url).await?, "Google Contacts").await?.json().await.map_err(http_error)?;
                    for p in data["connections"].as_array().into_iter().flatten() {
                        let updated = p["metadata"]["sources"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|s| s["updateTime"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.timestamp_millis()))
                            .max();
                        out.push(Entry { id: s(&p["resourceName"]), etag: s(&p["etag"]), updated, contact: from_google(p), raw: String::new() });
                    }
                    page = s(&data["nextPageToken"]);
                    if page.is_empty() {
                        break;
                    }
                }
            }
            Adapter::Microsoft { token } => {
                let mut url = "https://graph.microsoft.com/v1.0/me/contacts?$top=500".to_string();
                for _ in 0..MAX_PAGES {
                    let data: Value = check(request(Self::client().get(&url).bearer_auth(token), &url).await?, "Microsoft").await?.json().await.map_err(http_error)?;
                    for c in data["value"].as_array().into_iter().flatten() {
                        let updated = c["lastModifiedDateTime"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.timestamp_millis());
                        let etag = c["changeKey"].as_str().or(c["@odata.etag"].as_str()).unwrap_or_default().to_string();
                        out.push(Entry { id: s(&c["id"]), etag, updated, contact: from_graph(c), raw: String::new() });
                    }
                    match data["@odata.nextLink"].as_str() {
                        Some(n) => url = n.to_string(),
                        None => break,
                    }
                }
            }
        }
        Ok(out)
    }

    /// Create; returns (id, etag).
    pub async fn create(&self, contact: &Value) -> ApiResult<(String, String)> {
        match self {
            Adapter::CardDav { book, user, pass } => {
                let uid = uuid::Uuid::new_v4().to_string();
                let base = if book.ends_with('/') { book.clone() } else { format!("{book}/") };
                let href = join(&base, &format!("{uid}.vcf"));
                let mut c = contact.clone();
                c["uid"] = json!(uid);
                c["categories"] = json!([]);
                c["rev"] = json!("");
                let rb = Self::client()
                    .put(&href)
                    .header("Authorization", Self::basic(user, pass))
                    .header("Content-Type", "text/vcard; charset=utf-8")
                    .header("If-None-Match", "*")
                    .body(vcard::to_vcard(&c));
                let res = check(request(rb, &href).await?, "CardDAV").await?;
                let etag = match res.headers().get("etag").and_then(|e| e.to_str().ok()) {
                    Some(e) => e.to_string(),
                    None => self.etag_of(&href).await?,
                };
                Ok((href, etag))
            }
            Adapter::Google { token } => {
                let url = "https://people.googleapis.com/v1/people:createContact?personFields=metadata";
                let p: Value = check(request(Self::client().post(url).bearer_auth(token).json(&to_google(contact)), url).await?, "Google Contacts").await?.json().await.map_err(http_error)?;
                Ok((s(&p["resourceName"]), s(&p["etag"])))
            }
            Adapter::Microsoft { token } => {
                let url = "https://graph.microsoft.com/v1.0/me/contacts";
                let c: Value = check(request(Self::client().post(url).bearer_auth(token).json(&to_graph(contact)), url).await?, "Microsoft").await?.json().await.map_err(http_error)?;
                Ok((s(&c["id"]), c["changeKey"].as_str().or(c["@odata.etag"].as_str()).unwrap_or_default().to_string()))
            }
        }
    }

    /// Update; returns the new etag.
    pub async fn update(&self, entry: &Entry, contact: &Value) -> ApiResult<String> {
        match self {
            Adapter::CardDav { user, pass, .. } => {
                let base = if entry.raw.is_empty() {
                    let mut c = contact.clone();
                    c["uid"] = json!(uuid::Uuid::new_v4().to_string());
                    vcard::to_vcard(&c)
                } else {
                    entry.raw.clone()
                };
                let mut rb = Self::client()
                    .put(&entry.id)
                    .header("Authorization", Self::basic(user, pass))
                    .header("Content-Type", "text/vcard; charset=utf-8")
                    .body(merge_vcard(&base, contact));
                if !entry.etag.is_empty() {
                    rb = rb.header("If-Match", &entry.etag);
                }
                let res = request(rb, &entry.id).await?;
                if res.status().as_u16() == 412 {
                    return Err(conflict());
                }
                let res = check(res, "CardDAV").await?;
                match res.headers().get("etag").and_then(|e| e.to_str().ok()) {
                    Some(e) => Ok(e.to_string()),
                    None => self.etag_of(&entry.id).await,
                }
            }
            Adapter::Google { token } => {
                let url = format!(
                    "https://people.googleapis.com/v1/{}:updateContact?updatePersonFields=names,emailAddresses,phoneNumbers,organizations,addresses,birthdays,urls,biographies&personFields=metadata",
                    entry.id
                );
                let mut body = to_google(contact);
                body["etag"] = json!(entry.etag);
                let res = request(Self::client().patch(&url).bearer_auth(token).json(&body), &url).await?;
                if res.status().as_u16() == 400 {
                    let text = res.text().await.unwrap_or_default();
                    return Err(if text.to_lowercase().contains("etag") { conflict() } else { ApiError::new(format!("Google Contacts: {text}"), "CONTACTS_SERVER") });
                }
                let p: Value = check(res, "Google Contacts").await?.json().await.map_err(http_error)?;
                Ok(s(&p["etag"]))
            }
            Adapter::Microsoft { token } => {
                let url = format!("https://graph.microsoft.com/v1.0/me/contacts/{}", crate::mail::http::enc(&entry.id));
                let c: Value = check(request(Self::client().patch(&url).bearer_auth(token).json(&to_graph(contact)), &url).await?, "Microsoft").await?.json().await.map_err(http_error)?;
                Ok(c["changeKey"].as_str().or(c["@odata.etag"].as_str()).unwrap_or_default().to_string())
            }
        }
    }

    pub async fn remove(&self, entry: &Entry) -> ApiResult<()> {
        let (rb, url) = match self {
            Adapter::CardDav { user, pass, .. } => {
                let mut rb = Self::client().delete(&entry.id).header("Authorization", Self::basic(user, pass));
                if !entry.etag.is_empty() {
                    rb = rb.header("If-Match", &entry.etag);
                }
                (rb, entry.id.clone())
            }
            Adapter::Google { token } => {
                let url = format!("https://people.googleapis.com/v1/{}:deleteContact", entry.id);
                (Self::client().delete(&url).bearer_auth(token), url)
            }
            Adapter::Microsoft { token } => {
                let url = format!("https://graph.microsoft.com/v1.0/me/contacts/{}", crate::mail::http::enc(&entry.id));
                (Self::client().delete(&url).bearer_auth(token), url)
            }
        };
        let res = request(rb, &url).await?;
        match res.status().as_u16() {
            404 | 410 => Ok(()),
            412 => Err(conflict()),
            _ => check(res, "Contacts").await.map(|_| ()),
        }
    }
}

/// The address books of a CardDAV server: [{ url, name }].
pub async fn carddav_books(start: &str, user: &str, pass: &str) -> ApiResult<Vec<Value>> {
    let prop = |inner: &str| {
        format!(r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:prop>{inner}</d:prop></d:propfind>"#)
    };
    let propfind = async |url: &str, inner: &str, depth: &str| -> ApiResult<(String, String)> {
        let rb = Adapter::client()
            .request(reqwest::Method::from_bytes(b"PROPFIND").expect("method"), url)
            .header("Authorization", Adapter::basic(user, pass))
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(prop(inner));
        let res = check(request(rb, url).await?, "CardDAV").await?;
        let final_url = res.url().to_string();
        Ok((res.text().await.map_err(http_error)?, final_url))
    };
    let none = || ApiError::new("No CardDAV address book was found at this address.", "CARDDAV_NONE");
    let mut principal = None;
    for url in [join(start, "/.well-known/carddav"), start.to_string()] {
        match propfind(&url, "<d:current-user-principal/>", "0").await {
            Ok((text, at)) => {
                if let Some(href) = elements(elements(&text, "current-user-principal").first().map_or("", |s| s.as_str()), "href").first() {
                    principal = Some(join(&at, &xml_text(href)));
                    break;
                }
            }
            Err(e) if e.code == "CONTACTS_AUTH" || e.code == "CARDDAV_HTTPS" => return Err(e),
            Err(_) => {}
        }
    }
    let principal = principal.ok_or_else(none)?;
    let (t2, at2) = propfind(&principal, "<card:addressbook-home-set/>", "0").await?;
    let home_href = elements(elements(&t2, "addressbook-home-set").first().map_or("", |s| s.as_str()), "href").into_iter().next().ok_or_else(none)?;
    let home = join(&at2, &xml_text(&home_href));
    let (t3, at3) = propfind(&home, "<d:resourcetype/><d:displayname/>", "1").await?;
    let is_book = regex::Regex::new(r"<(?:[A-Za-z0-9_-]+:)?addressbook[\s/>]").expect("regex");
    let books: Vec<Value> = elements(&t3, "response")
        .iter()
        .filter(|r| is_book.is_match(r))
        .filter_map(|r| {
            let href = elements(r, "href").into_iter().next()?;
            Some(json!({ "url": join(&at3, &xml_text(&href)), "name": xml_text(elements(r, "displayname").first().map_or("", |s| s.trim())) }))
        })
        .collect();
    if books.is_empty() {
        return Err(none());
    }
    Ok(books)
}

/* ------------------------------------------------------------------ */
/* Synchronisation                                                     */
/* ------------------------------------------------------------------ */

fn remote_fields(remote: &Value, with_photo: bool) -> Value {
    let mut out = json!({});
    for k in FIELDS {
        out[k] = if remote[k].is_null() {
            if ["emails", "phones", "addresses"].contains(&k) { json!([]) } else { json!("") }
        } else {
            remote[k].clone()
        };
    }
    if with_photo {
        out["photo"] = json!(s(&remote["photo"]));
    }
    out
}

/// Synchronise one account's address book. { pulled, pushed, deleted, conflicts }.
pub async fn sync_link(book: &Book, dir: &Path, account: &str, adapter: &Adapter) -> ApiResult<Value> {
    let mut items = load_state(dir, account);
    let with_photo = adapter.photos();
    let remote = adapter.list().await?;
    let by_id: HashMap<String, Entry> = remote.iter().map(|r| (r.id.clone(), r.clone())).collect();
    let (mut pulled, mut pushed, mut deleted, mut conflicts) = (0, 0, 0, 0);
    let local = || -> HashMap<String, Value> { book.all().into_iter().map(|c| (s(&c["uid"]), c)).collect() };
    let mut mine = local();
    let linked: Vec<String> = items.values().filter_map(|v| v["id"].as_str().map(str::to_string)).collect();
    let gone = linked.iter().filter(|id| !by_id.contains_key(*id)).count();
    if linked.len() > 5 && gone * 2 > linked.len() {
        return Err(ApiError::new("The server reports most contacts as deleted; nothing was changed.", "CONTACTS_MASS_DELETE"));
    }
    // Store remote fields into a local contact (None: nothing usable).
    let apply = |mine: &mut HashMap<String, Value>, uid: &str, fields: &Value| -> Option<Value> {
        let mut merged = mine.get(uid).cloned().unwrap_or_else(|| json!({}));
        for (k, v) in fields.as_object()? {
            merged[k] = v.clone();
        }
        merged["uid"] = json!(uid);
        merged["deleted"] = json!(false);
        let saved = book.save_contact(&merged).ok()?;
        mine.insert(uid.to_string(), saved.clone());
        Some(saved)
    };
    let state = |id: &str, etag: &str, c: &Value| json!({ "id": id, "etag": etag, "hash": fingerprint(c, with_photo) });
    let mut mapped = HashSet::new();
    // 1. Linked contacts.
    for (uid, st) in items.clone() {
        let c = mine.get(&uid).cloned();
        let r = st["id"].as_str().and_then(|id| by_id.get(id)).cloned();
        if let Some(r) = &r {
            mapped.insert(r.id.clone());
        }
        let local_gone = c.as_ref().is_none_or(|c| crate::json::truthy(&c["deleted"]));
        let local_changed = !local_gone && c.as_ref().is_some_and(|c| fingerprint(c, with_photo) != s(&st["hash"]));
        let remote_changed = r.as_ref().is_some_and(|r| r.etag != s(&st["etag"]));
        let result: ApiResult<()> = async {
            match (&r, &c) {
                (None, _) if local_gone => {
                    items.remove(&uid);
                }
                (None, Some(c)) => {
                    if local_changed {
                        let (id, etag) = adapter.create(c).await?;
                        items.insert(uid.clone(), state(&id, &etag, c));
                        pushed += 1;
                    } else {
                        book.delete(std::slice::from_ref(&uid))?;
                        mine = local();
                        items.remove(&uid);
                        deleted += 1;
                    }
                }
                (Some(r), _) if local_gone => {
                    if remote_changed {
                        if let Some(saved) = apply(&mut mine, &uid, &remote_fields(&r.contact, with_photo)) {
                            items.insert(uid.clone(), state(&r.id, &r.etag, &saved));
                        }
                        pulled += 1;
                    } else {
                        adapter.remove(r).await?;
                        items.remove(&uid);
                        deleted += 1;
                    }
                }
                (Some(r), Some(c)) if local_changed && remote_changed => {
                    conflicts += 1;
                    let local_time = crate::mail::mime::ms_from_iso(c["rev"].as_str().unwrap_or_default());
                    if r.updated.is_some_and(|u| local_time > u) {
                        let etag = adapter.update(r, c).await?;
                        items.insert(uid.clone(), state(&r.id, &etag, c));
                        pushed += 1;
                    } else {
                        if let Some(saved) = apply(&mut mine, &uid, &remote_fields(&r.contact, with_photo)) {
                            items.insert(uid.clone(), state(&r.id, &r.etag, &saved));
                        }
                        pulled += 1;
                    }
                }
                (Some(r), Some(c)) if local_changed => {
                    let etag = adapter.update(r, c).await?;
                    items.insert(uid.clone(), state(&r.id, &etag, c));
                    pushed += 1;
                }
                (Some(r), _) if remote_changed => {
                    if let Some(saved) = apply(&mut mine, &uid, &remote_fields(&r.contact, with_photo)) {
                        items.insert(uid.clone(), state(&r.id, &r.etag, &saved));
                    }
                    pulled += 1;
                }
                _ => {}
            }
            Ok(())
        }
        .await;
        match result {
            Err(e) if e.code != "CONFLICT" => return Err(e),
            _ => {}
        }
    }
    // 2. New on the server.
    let mut linked_uids: HashSet<String> = items.keys().cloned().collect();
    for r in &remote {
        if mapped.contains(&r.id) {
            continue;
        }
        let mut shaped = r.contact.clone();
        shaped["uid"] = json!("x");
        let rc = normalize(&shaped);
        let addresses: HashSet<String> = rc["emails"].as_array().into_iter().flatten().filter_map(|e| e["value"].as_str()).map(str::to_lowercase).collect();
        let name_key = |x: &Value| s(&x["name"]).trim().to_lowercase();
        let found = mine
            .values()
            .find(|c| {
                !crate::json::truthy(&c["deleted"])
                    && !linked_uids.contains(&s(&c["uid"]))
                    && (c["emails"].as_array().into_iter().flatten().any(|e| addresses.contains(&s(&e["value"]).to_lowercase()))
                        || (c["emails"] == json!([]) && addresses.is_empty() && !name_key(c).is_empty() && name_key(c) == name_key(&rc)))
            })
            .map(|c| s(&c["uid"]));
        if let Some(uid) = found {
            let mut incoming = rc.clone();
            incoming["uid"] = json!(uid);
            book.import(&[incoming])?;
            mine = local();
            let merged = mine.get(&uid).cloned().unwrap_or_default();
            let mut theirs = rc.clone();
            if !with_photo {
                theirs["photo"] = json!("");
            }
            if fingerprint(&merged, with_photo) != fingerprint(&theirs, with_photo) {
                match adapter.update(r, &merged).await {
                    Ok(etag) => {
                        items.insert(uid.clone(), state(&r.id, &etag, &merged));
                        pushed += 1;
                    }
                    Err(e) if e.code == "CONFLICT" => continue,
                    Err(e) => return Err(e),
                }
            } else {
                items.insert(uid.clone(), state(&r.id, &r.etag, &merged));
            }
            linked_uids.insert(uid);
            continue;
        }
        let uid = uuid::Uuid::new_v4().to_string();
        let Some(saved) = apply(&mut mine, &uid, &remote_fields(&r.contact, with_photo)) else { continue };
        items.insert(uid.clone(), state(&r.id, &r.etag, &saved));
        linked_uids.insert(uid);
        pulled += 1;
    }
    // 3. New here (not collected automatically).
    let fresh: Vec<Value> = mine
        .values()
        .filter(|c| !crate::json::truthy(&c["deleted"]) && !crate::json::truthy(&c["collected"]) && !linked_uids.contains(&s(&c["uid"])))
        .cloned()
        .collect();
    for c in fresh {
        let (id, etag) = adapter.create(&c).await?;
        items.insert(s(&c["uid"]), state(&id, &etag, &c));
        pushed += 1;
        save_state(dir, account, &items)?;
    }
    save_state(dir, account, &items)?;
    Ok(json!({ "pulled": pulled, "pushed": pushed, "deleted": deleted, "conflicts": conflicts }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vcard_merge_keeps_unknown_fields() {
        let remote = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:abc\r\nFN:Old\r\nitem1.EMAIL:o@x.y\r\nitem1.X-ABLabel:Private\r\nX-CUSTOM:keep\r\nEND:VCARD\r\n";
        let out = merge_vcard(remote, &json!({ "name": "New", "emails": [{ "type": "home", "value": "n@x.y" }] }));
        assert!(out.contains("X-CUSTOM:keep") && out.contains("UID:abc") && out.contains("FN:New"));
        assert!(!out.contains("X-ABLabel") && !out.contains("o@x.y"));
        let g = to_google(&json!({ "name": "A", "first": "A", "last": "B", "birthday": "1990-02-03", "emails": [], "phones": [] }));
        assert_eq!(from_google(&g)["birthday"], "1990-02-03");
        assert_eq!(fingerprint(&json!({ "name": "x" }), false), fingerprint(&json!({ "name": " x " }), false));
    }
}
