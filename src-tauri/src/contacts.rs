use tauri::AppHandle;
pub fn sync_links_soon(_app: &AppHandle) {}

/// Is an address in the address book?
pub fn is_contact(_app: &AppHandle, _address: &str) -> bool {
    false
}

/// Domains of all addresses in the address book.
pub fn email_domains(_app: &AppHandle) -> std::collections::HashSet<String> {
    Default::default()
}

/// Add people one wrote to (setting "collect recipients").
pub fn collect(_app: &AppHandle, _people: &[crate::mail::mime::Addr]) {}
