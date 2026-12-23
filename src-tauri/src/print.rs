//! Printing a message and saving it as PDF.
//!
//! The main window builds the page to print (render.js printDocument: the
//! sanitised message, its header and an own Content-Security-Policy). It is
//! shown in a print window (ui/print.html), which works as print preview:
//!
//! * **print** - the system's print dialog of that window;
//! * **PDF** - the user chooses the file, then the web view writes it
//!   directly: WebView2 `PrintToPdf` (Windows), WKWebView `createPDF`
//!   (macOS), WebKitGTK print operation to a file (Linux). Paper size A4,
//!   or US Letter in countries that use it. On iOS and Android the system's
//!   print dialog offers "Save as PDF" itself.

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Countries that print on US Letter instead of A4.
const LETTER_COUNTRIES: [&str; 9] = ["US", "CA", "MX", "PH", "CO", "CL", "VE", "GT", "PR"];

/// A print job waiting for its window.
struct Job {
    html: String,
    pdf: Option<PathBuf>,
    reply: Option<tokio::sync::oneshot::Sender<bool>>,
}

static JOBS: Mutex<Option<HashMap<String, Job>>> = Mutex::new(None);
static COUNTER: AtomicUsize = AtomicUsize::new(1);

/// Does the system use US Letter paper?
pub fn letter_paper() -> bool {
    let loc = crate::i18n::system_locale();
    let country = loc.rsplit(['-', '_']).next().unwrap_or_default().to_ascii_uppercase();
    LETTER_COUNTRIES.contains(&country.as_str())
}

/// Print a page or save it as PDF; false when the user cancelled.
pub async fn print_page(ctx: &Ctx, html: &str, pdf: bool, title: &str) -> ApiResult {
    let mut target = None;
    if pdf && cfg!(desktop) {
        let name: String = title.chars().map(|c| if "\\/:*?\"<>|\r\n".contains(c) { '_' } else { c }).take(100).collect();
        let name = if name.trim().is_empty() { "message".to_string() } else { name.trim().to_string() };
        match crate::system::save_dialog(ctx, &format!("{name}.pdf"), Some(("PDF", &["pdf"]))).await {
            Some(p) => target = Some(p),
            None => return Ok(json!(false)),
        }
    }
    let label = format!("print-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = tokio::sync::oneshot::channel();
    JOBS.lock().get_or_insert_with(HashMap::new).insert(label.clone(), Job { html: html.to_string(), pdf: target.clone(), reply: Some(tx) });
    let builder = WebviewWindowBuilder::new(&ctx.app, &label, WebviewUrl::App("print.html".into()));
    #[cfg(desktop)]
    let builder = builder
        .title(if title.is_empty() { crate::windows::TITLE } else { title })
        .inner_size(820.0, 900.0)
        // A PDF is written without showing the page.
        .visible(target.is_none())
        .disable_drag_drop_handler();
    builder.build().map_err(|e| ApiError::msg(e.to_string()))?;
    Ok(json!(rx.await.unwrap_or(false)))
}

/// print:document - the page for the asking print window (once).
pub fn document(label: &str) -> Value {
    JOBS.lock().as_ref().and_then(|j| j.get(label)).map(|j| json!(j.html)).unwrap_or(json!(""))
}

/// print:ready - the page is laid out: print it or write the PDF.
pub fn ready(app: &AppHandle, label: &str) {
    let Some(mut job) = JOBS.lock().as_mut().and_then(|j| j.remove(label)) else { return };
    let Some(win) = app.get_webview_window(label) else { return };
    let reply = job.reply.take();
    let done = move |ok: bool| {
        if let Some(r) = reply {
            let _ = r.send(ok);
        }
    };
    match job.pdf {
        None => {
            // The print dialog belongs to the preview window, which stays
            // open until the user closes it.
            done(print_window(&win));
        }
        Some(path) => {
            let w2 = win.clone();
            write_pdf(&win, path, letter_paper(), Box::new(move |ok| {
                done(ok);
                let _ = w2.destroy();
            }));
        }
    }
}

type Done = Box<dyn FnOnce(bool) + Send + 'static>;

/// Linux: WebKitGTK prints to a PDF file without a dialog.
#[cfg(target_os = "linux")]
fn write_pdf(win: &tauri::WebviewWindow, path: PathBuf, letter: bool, done: Done) {
    let done = std::sync::Arc::new(Mutex::new(Some(done)));
    let d2 = done.clone();
    let res = win.with_webview(move |wv| {
        use webkit2gtk::PrintOperationExt;
        let op = webkit2gtk::PrintOperation::new(&wv.inner());
        let settings = gtk::PrintSettings::new();
        settings.set_printer("Print to File");
        settings.set(gtk::PRINT_SETTINGS_OUTPUT_FILE_FORMAT, Some("pdf"));
        let uri = url::Url::from_file_path(&path).map(|u| u.to_string()).unwrap_or_default();
        settings.set(gtk::PRINT_SETTINGS_OUTPUT_URI, Some(&uri));
        let setup = gtk::PageSetup::new();
        let paper = gtk::PaperSize::new(Some(if letter { "na_letter" } else { "iso_a4" }));
        setup.set_paper_size_and_default_margins(&paper);
        op.set_print_settings(&settings);
        op.set_page_setup(&setup);
        let ok_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let f2 = ok_flag.clone();
        op.connect_failed(move |_, _| f2.store(false, std::sync::atomic::Ordering::SeqCst));
        let d3 = d2.clone();
        op.connect_finished(move |_| {
            if let Some(f) = d3.lock().take() {
                f(ok_flag.load(std::sync::atomic::Ordering::SeqCst));
            }
        });
        op.print();
    });
    if res.is_err()
        && let Some(f) = done.lock().take() {
            f(false);
        }
}

/// Windows: WebView2 writes the PDF itself.
#[cfg(target_os = "windows")]
fn write_pdf(win: &tauri::WebviewWindow, path: PathBuf, letter: bool, done: Done) {
    let done = std::sync::Arc::new(Mutex::new(Some(done)));
    let d2 = done.clone();
    let res = win.with_webview(move |wv| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_2, ICoreWebView2_7, ICoreWebView2Environment6};
        use webview2_com::PrintToPdfCompletedHandler;
        use windows::core::{HSTRING, Interface};
        let finish = move |ok: bool| {
            if let Some(f) = d2.lock().take() {
                f(ok);
            }
        };
        let run = || -> windows::core::Result<()> {
            unsafe {
                let core = wv.controller().CoreWebView2()?;
                let wv7: ICoreWebView2_7 = core.cast()?;
                let env: ICoreWebView2Environment6 = core.cast::<ICoreWebView2_2>()?.Environment()?.cast()?;
                let settings = env.CreatePrintSettings()?;
                // Inches.
                if letter {
                    settings.SetPageWidth(8.5)?;
                    settings.SetPageHeight(11.0)?;
                } else {
                    settings.SetPageWidth(8.27)?;
                    settings.SetPageHeight(11.69)?;
                }
                settings.SetShouldPrintBackgrounds(true)?;
                let f2 = finish.clone();
                let handler = PrintToPdfCompletedHandler::create(Box::new(move |res, ok| {
                    f2(res.is_ok() && ok);
                    Ok(())
                }));
                wv7.PrintToPdf(&HSTRING::from(path.as_os_str()), &settings, &handler)
            }
        };
        if run().is_err() {
            finish(false);
        }
    });
    if res.is_err() {
        if let Some(f) = done.lock().take() {
            f(false);
        }
    }
}

/// macOS: WKWebView creates the PDF data (macOS 11 and later).
#[cfg(target_os = "macos")]
fn write_pdf(win: &tauri::WebviewWindow, path: PathBuf, _letter: bool, done: Done) {
    let done = std::sync::Arc::new(Mutex::new(Some(done)));
    let d2 = done.clone();
    let res = win.with_webview(move |wv| {
        use block2::RcBlock;
        use objc2_foundation::{NSData, NSError};
        use objc2_web_kit::WKWebView;
        let webview: &WKWebView = unsafe { &*(wv.inner() as *const WKWebView) };
        let block = RcBlock::new(move |data: *mut NSData, _err: *mut NSError| {
            let ok = if data.is_null() {
                false
            } else {
                let bytes = unsafe { (*data).to_vec() };
                std::fs::write(&path, bytes).is_ok()
            };
            if let Some(f) = d2.lock().take() {
                f(ok);
            }
        });
        unsafe { webview.createPDFWithConfiguration_completionHandler(None, &block) };
    });
    if res.is_err() {
        if let Some(f) = done.lock().take() {
            f(false);
        }
    }
}

/// iOS and Android: the system's print dialog (it offers PDF itself).
#[cfg(mobile)]
fn write_pdf(win: &tauri::WebviewWindow, _path: PathBuf, _letter: bool, done: Done) {
    done(print_window(win));
}

/// Open the print dialog of the system for a window.
#[cfg(desktop)]
fn print_window(win: &tauri::WebviewWindow) -> bool {
    win.print().is_ok()
}

/// Phones and tablets: Tauri has no print call there; the page asks its
/// web view to print.
#[cfg(mobile)]
fn print_window(win: &tauri::WebviewWindow) -> bool {
    win.eval("window.print()").is_ok()
}
