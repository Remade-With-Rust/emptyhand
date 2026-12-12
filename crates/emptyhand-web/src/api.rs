//! Talking to `emptyhand web`: the token the address carries (kept for this origin, sent as a header, never a
//! cookie), JSON requests, and one event stream per open session. A port of `auth.js` and the fetch half of
//! `app.js`.

use std::cell::RefCell;

use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

const KEY: &str = "emptyhandAuthToken";

pub const GONE: &str = "Emptyhand's server cannot be reached. Is `emptyhand web` still running? What you typed is kept.";
pub const STALE: &str = "This page is from a server that has since restarted. Open the address `emptyhand web` printed (running it again prints it); \
                         what you typed is kept.";

thread_local! {
    static TOKEN: RefCell<String> = const { RefCell::new(String::new()) };
}

/// What a refused request says: the server's message, its code, its status.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub message: String,
    pub code: String,
    pub status: u16,
    pub data: Value,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub type Result<T> = std::result::Result<T, ApiError>;

fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

pub fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

/// Take the token from the address (it is kept, and taken out of the address), else the one kept before.
pub fn init_token() {
    let w = window();
    let loc = w.location();
    let search = loc.search().unwrap_or_default();
    let params = web_sys::UrlSearchParams::new_with_str(&search).ok();
    let given = params.as_ref().and_then(|p| p.get("token")).unwrap_or_default();
    if !given.is_empty() {
        if let Some(s) = storage() {
            let _ = s.set_item(KEY, &given);
        }
        if let Some(p) = &params {
            p.delete("token");
            let q: String = p.to_string().into();
            let path = loc.pathname().unwrap_or_default();
            let hash = loc.hash().unwrap_or_default();
            let url = format!("{path}{}{hash}", if q.is_empty() { String::new() } else { format!("?{q}") });
            if let Ok(h) = w.history() {
                let _ = h.replace_state_with_url(&JsValue::NULL, "", Some(&url));
            }
        }
    }
    let token = if given.is_empty() { storage().and_then(|s| s.get_item(KEY).ok().flatten()).unwrap_or_default() } else { given };
    TOKEN.with(|t| *t.borrow_mut() = token);
}

pub fn token() -> String {
    TOKEN.with(|t| t.borrow().clone())
}

fn gone() -> ApiError {
    ApiError { message: GONE.into(), code: "gone".into(), status: 0, data: Value::Null }
}

async fn request(path: &str, body: Option<&Value>) -> Result<web_sys::Response> {
    let opts = web_sys::RequestInit::new();
    let headers = web_sys::Headers::new().map_err(|_| gone())?;
    let _ = headers.set("Authorization", &format!("Bearer {}", token()));
    if let Some(b) = body {
        opts.set_method("POST");
        let _ = headers.set("Content-Type", "application/json");
        opts.set_body(&JsValue::from_str(&b.to_string()));
    }
    opts.set_headers(&headers);
    let req = web_sys::Request::new_with_str_and_init(path, &opts).map_err(|_| gone())?;
    let resp = JsFuture::from(window().fetch_with_request(&req)).await.map_err(|_| gone())?;
    resp.dyn_into::<web_sys::Response>().map_err(|_| gone())
}

/// One answer as `readResponse` reads it: 401/403 is the page outliving its server; anything else not-ok raises
/// the server's message.
async fn read(resp: web_sys::Response) -> Result<Value> {
    let status = resp.status();
    let text = match resp.text() {
        Ok(p) => JsFuture::from(p).await.ok().and_then(|t| t.as_string()).unwrap_or_default(),
        Err(_) => String::new(),
    };
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({"error": format!("The server answered {status}.")}));
    if status == 401 || status == 403 {
        return Err(ApiError { message: STALE.into(), code: "stale".into(), status, data });
    }
    if !(200..300).contains(&status) {
        let message = data.get("error").and_then(Value::as_str).unwrap_or("The request failed.").to_string();
        let code = data.get("code").and_then(Value::as_str).unwrap_or("").to_string();
        return Err(ApiError { message, code, status, data });
    }
    Ok(data)
}

pub async fn get(path: &str) -> Result<Value> {
    read(request(path, None).await?).await
}

pub async fn post(path: &str, body: Value) -> Result<Value> {
    read(request(path, Some(&body)).await?).await
}

/// A file's bytes as a download the browser saves (export, download).
pub async fn save(path: &str, name: &str) -> Result<()> {
    let resp = request(path, None).await?;
    if !resp.ok() {
        return read(resp).await.map(|_| ());
    }
    let blob = JsFuture::from(resp.blob().map_err(|_| gone())?).await.map_err(|_| gone())?;
    let blob: web_sys::Blob = blob.dyn_into().map_err(|_| gone())?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|_| gone())?;
    let doc = window().document().expect("document");
    if let Ok(a) = doc.create_element("a") {
        let _ = a.set_attribute("href", &url);
        let _ = a.set_attribute("download", name);
        if let Some(body) = doc.body() {
            let _ = body.append_child(&a);
            if let Some(h) = a.dyn_ref::<web_sys::HtmlElement>() {
                h.click();
            }
            a.remove();
        }
    }
    Ok(())
}

pub fn enc(s: &str) -> String {
    js_sys::encode_uri_component(s).as_string().unwrap_or_default()
}

/// The open session's event stream: each event to `on_event`; `on_error` when the connection drops.
pub struct Stream {
    source: web_sys::EventSource,
    _message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _error: Closure<dyn FnMut(web_sys::Event)>,
}

impl Stream {
    pub fn open(url: &str, mut on_event: impl FnMut(Value) + 'static, mut on_error: impl FnMut(bool) + 'static) -> Option<Self> {
        let source = web_sys::EventSource::new(url).ok()?;
        let message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
            if let Some(text) = e.data().as_string()
                && let Ok(v) = serde_json::from_str::<Value>(&text) {
                    on_event(v);
                }
        });
        let probe = source.clone();
        let error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
            on_error(probe.ready_state() == web_sys::EventSource::CLOSED);
        });
        source.set_onmessage(Some(message.as_ref().unchecked_ref()));
        source.set_onerror(Some(error.as_ref().unchecked_ref()));
        Some(Self { source, _message: message, _error: error })
    }

    pub fn close(&self) {
        self.source.close();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.source.close();
    }
}

pub async fn sleep_ms(ms: i32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(p).await;
}

pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

pub async fn copy_text(text: &str) -> bool {
    let clip = window().navigator().clipboard();
    JsFuture::from(clip.write_text(text)).await.is_ok()
}
