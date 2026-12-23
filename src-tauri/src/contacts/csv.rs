//! Contacts as CSV: import of the files Outlook, Google, Thunderbird and
//! others write (English and German column names), and export in the
//! layout of Outlook.

use serde_json::{Value, json};

const COLUMNS: &[(&str, &[&str])] = &[
    ("name", &["name", "display name", "full name", "anzeigename", "vollständiger name", "file as"]),
    ("first", &["first name", "given name", "vorname"]),
    ("last", &["last name", "family name", "surname", "nachname"]),
    ("email1", &["e-mail address", "email address", "e-mail 1 - value", "primary email", "e-mail-adresse", "e-mail", "email", "erste e-mail-adresse"]),
    ("email2", &["e-mail 2 address", "e-mail 2 - value", "secondary email", "e-mail 2: adresse", "e-mail 2", "zweite e-mail-adresse"]),
    ("email3", &["e-mail 3 address", "e-mail 3 - value", "e-mail 3: adresse", "e-mail 3"]),
    ("mobile", &["mobile phone", "mobile", "mobile number", "mobiltelefon", "handy"]),
    ("home", &["home phone", "telefon privat", "privat"]),
    ("work", &["business phone", "work phone", "telefon geschäftlich", "geschäftlich", "dienstlich"]),
    ("phone", &["phone 1 - value", "phone", "telefon", "primary phone"]),
    ("org", &["company", "organization", "organization name", "organization 1 - name", "firma", "organisation"]),
    ("title", &["job title", "title", "organization 1 - title", "position", "berufsbezeichnung"]),
    ("street", &["home street", "street", "address 1 - street", "straße privat", "straße", "privatadresse"]),
    ("city", &["home city", "city", "address 1 - city", "ort privat", "ort", "stadt"]),
    ("region", &["home state", "state", "address 1 - region", "bundesland privat", "bundesland", "region"]),
    ("zip", &["home postal code", "postal code", "zip", "address 1 - postal code", "postleitzahl privat", "postleitzahl", "plz"]),
    ("country", &["home country/region", "country", "address 1 - country", "land/region privat", "land"]),
    ("birthday", &["birthday", "geburtstag"]),
    ("website", &["web page", "website", "website 1 - value", "webseite", "webadresse"]),
    ("notes", &["notes", "note", "notizen", "anmerkungen"]),
    ("categories", &["categories", "group membership", "kategorien", "labels"]),
];

/// The separator the first line uses most: comma, semicolon or tab.
fn separator_of(text: &str) -> char {
    let first = text.lines().next().unwrap_or_default();
    let mut best = (',', 0);
    for c in [',', ';', '\t'] {
        let n = first.matches(c).count();
        if n > best.1 {
            best = (c, n);
        }
    }
    best.0
}

/// Rows of a CSV text (quotes, doubled quotes, line breaks in cells).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let sep = separator_of(text);
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut it = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(ch) = it.next() {
        if quoted {
            if ch == '"' && it.peek() == Some(&'"') {
                cur.push('"');
                it.next();
            } else if ch == '"' {
                quoted = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '"' {
            quoted = true;
        } else if ch == sep {
            row.push(std::mem::take(&mut cur));
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && it.peek() == Some(&'\n') {
                it.next();
            }
            row.push(std::mem::take(&mut cur));
            if row.iter().any(|x| !x.is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            cur.push(ch);
        }
    }
    row.push(cur);
    if row.iter().any(|x| !x.is_empty()) {
        rows.push(row);
    }
    rows
}

fn parse_date(v: &str) -> String {
    let t = v.trim();
    let pad = |s: &str| format!("{s:0>2}");
    let caps = |re: &str| regex::Regex::new(re).expect("regex").captures(t);
    if let Some(m) = caps(r"^(\d{4})-(\d{1,2})-(\d{1,2})") {
        return format!("{}-{}-{}", &m[1], pad(&m[2]), pad(&m[3]));
    }
    if let Some(m) = caps(r"^(\d{1,2})\.(\d{1,2})\.(\d{4})$") {
        return format!("{}-{}-{}", &m[3], pad(&m[2]), pad(&m[1]));
    }
    if let Some(m) = caps(r"^(\d{1,2})/(\d{1,2})/(\d{4})$") {
        return format!("{}-{}-{}", &m[3], pad(&m[1]), pad(&m[2]));
    }
    String::new()
}

/// Contacts of a CSV file (not yet normalised).
pub fn parse(text: &str) -> Vec<Value> {
    let rows = parse_csv(text);
    if rows.len() < 2 {
        return Vec::new();
    }
    let head: Vec<String> = rows[0].iter().map(|h| h.trim().to_lowercase()).collect();
    let col = |f: &str| -> Option<usize> {
        let names = COLUMNS.iter().find(|(n, _)| *n == f)?.1;
        head.iter().position(|h| names.contains(&h.as_str()))
    };
    let cols: Vec<(&str, Option<usize>)> = COLUMNS.iter().map(|(f, _)| (*f, col(f))).collect();
    rows[1..]
        .iter()
        .map(|row| {
            let get = |f: &str| -> String {
                cols.iter().find(|(n, _)| *n == f).and_then(|(_, i)| *i).and_then(|i| row.get(i)).map(|v| v.trim().to_string()).unwrap_or_default()
            };
            let emails: Vec<Value> = ["email1", "email2", "email3"]
                .iter()
                .flat_map(|f| get(f).split(":::").map(|v| v.trim().to_string()).collect::<Vec<_>>())
                .filter(|v| v.contains('@'))
                .map(|v| json!({ "type": "other", "value": v }))
                .collect();
            let phones: Vec<Value> = [("mobile", "mobile"), ("home", "home"), ("work", "work"), ("phone", "other")]
                .iter()
                .filter_map(|(f, t)| Some(get(f)).filter(|v| !v.is_empty()).map(|v| json!({ "type": t, "value": v })))
                .collect();
            let addr = json!({ "type": "home", "street": get("street"), "city": get("city"), "region": get("region"), "zip": get("zip"), "country": get("country") });
            let has_addr = ["street", "city", "zip", "country"].iter().any(|k| addr[k] != "");
            let cats: Vec<String> = regex::Regex::new(r"\s*(?::::|;|,)\s*")
                .expect("regex")
                .split(&get("categories"))
                .map(|x| x.trim_start_matches("* ").trim().to_string())
                .filter(|x| !x.is_empty() && !x.to_lowercase().trim_start_matches('*').trim().eq("mycontacts"))
                .collect();
            json!({
                "name": get("name"), "first": get("first"), "last": get("last"), "emails": emails, "phones": phones,
                "org": get("org"), "title": get("title"), "addresses": if has_addr { vec![addr] } else { vec![] },
                "birthday": parse_date(&get("birthday")), "website": get("website"), "notes": get("notes"), "categories": cats,
            })
        })
        .collect()
}

/// A cell: formulas are defused, quotes where needed.
fn cell(v: &str) -> String {
    let mut s = v.to_string();
    if s.starts_with(['=', '+', '-', '@']) {
        s.insert(0, '\'');
    }
    if s.contains(['"', ',', '\r', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

const EXPORT_HEAD: [&str; 20] = [
    "Name", "First Name", "Last Name", "E-mail Address", "E-mail 2 Address", "E-mail 3 Address", "Mobile Phone", "Home Phone",
    "Business Phone", "Company", "Job Title", "Home Street", "Home City", "Home State", "Home Postal Code", "Home Country/Region",
    "Birthday", "Web Page", "Notes", "Categories",
];

pub fn export(list: &[Value]) -> String {
    let mut lines = vec![EXPORT_HEAD.join(",")];
    for c in list {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let phone = |t: &str| c["phones"].as_array().into_iter().flatten().find(|p| p["type"] == t).map(|p| s(&p["value"])).unwrap_or_default();
        let a = &c["addresses"][0];
        let work = Some(phone("work")).filter(|p| !p.is_empty()).unwrap_or_else(|| phone("other"));
        let cats: Vec<String> = c["categories"].as_array().into_iter().flatten().map(s).collect();
        let cells = [
            s(&c["name"]), s(&c["first"]), s(&c["last"]), s(&c["emails"][0]["value"]), s(&c["emails"][1]["value"]), s(&c["emails"][2]["value"]),
            phone("mobile"), phone("home"), work, s(&c["org"]), s(&c["title"]), s(&a["street"]), s(&a["city"]), s(&a["region"]), s(&a["zip"]),
            s(&a["country"]), s(&c["birthday"]), s(&c["website"]), s(&c["notes"]), cats.join(";"),
        ];
        lines.push(cells.iter().map(|c| cell(c)).collect::<Vec<_>>().join(","));
    }
    format!("\u{feff}{}\r\n", lines.join("\r\n"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn csv_round_trip() {
        let list = vec![serde_json::json!({ "name": "A, B", "emails": [{ "value": "a@b.c" }], "phones": [{ "type": "mobile", "value": "+1" }], "categories": ["x"] })];
        let back = super::parse(&super::export(&list));
        assert_eq!(back[0]["name"], "A, B");
        assert_eq!(back[0]["emails"][0]["value"], "a@b.c");
        assert_eq!(back[0]["phones"][0]["value"], "'+1");
        let de = super::parse("Vorname;Nachname;E-Mail-Adresse;Geburtstag\nJörg;Müller;j@m.de;3.4.1980\n");
        assert_eq!(de[0]["birthday"], "1980-04-03");
    }
}
