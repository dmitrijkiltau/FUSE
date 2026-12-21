use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use fuse_rt::json as rt_json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha384};

const ASSET_MAP_ENV: &str = "FUSE_ASSET_MAP";

pub(crate) fn resolve_asset_href(raw: &str) -> String {
    let trimmed = raw.trim();
    let (path, suffix) = split_suffix(trimmed);
    let key = normalize_asset_key(path);
    if key.is_empty() {
        return format!("/{suffix}");
    }
    let base = asset_map_lookup(&key).unwrap_or_else(|| format!("/{key}"));
    if suffix.is_empty() {
        base
    } else {
        format!("{base}{suffix}")
    }
}

fn split_suffix(raw: &str) -> (&str, &str) {
    let mut query = raw.find('?');
    if let Some(hash) = raw.find('#') {
        query = match query {
            Some(existing) if existing < hash => Some(existing),
            _ => Some(hash),
        };
    }
    match query {
        Some(idx) => (&raw[..idx], &raw[idx..]),
        None => (raw, ""),
    }
}

fn normalize_asset_key(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

fn asset_map_lookup(key: &str) -> Option<String> {
    let raw = std::env::var(ASSET_MAP_ENV).ok()?;
    let rt_json::JsonValue::Object(entries) = rt_json::decode(&raw).ok()? else {
        return None;
    };
    if let Some(rt_json::JsonValue::String(value)) = entries.get(key) {
        return Some(normalize_href(value));
    }
    let slash_key = format!("/{key}");
    if let Some(rt_json::JsonValue::String(value)) = entries.get(&slash_key) {
        return Some(normalize_href(value));
    }
    None
}

fn normalize_href(raw: &str) -> String {
    if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{raw}")
    }
}

/// Public path prefix under which imported web assets are served (RFC 0024).
/// Struct name of the value a web asset import evaluates to.
pub const WEB_ASSET_TYPE: &str = "std.Asset";

pub const WEB_ASSET_PREFIX: &str = "/_assets";

/// A `.css`, `.js`, `.mjs` or `.svg` file imported with `import Name from "path.ext"` (RFC 0024).
/// The bytes travel with the program (and into AOT binaries), so serving reads no file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAsset {
    /// Root-absolute public URL: `/_assets/<stem>.<hash>.<ext>`.
    pub url: String,
    /// Subresource Integrity digest: `sha384-<base64>`.
    pub integrity: String,
    /// The exact UTF-8 contents.
    pub text: String,
    pub content_type: String,
}

/// The content type served for an imported web asset extension, `None` for other extensions.
/// Whether a request-relative path may be served from `static_dir`.
/// Rejects traversal and hidden path segments (`.env`, `.git/...`); `.well-known` is allowed.
pub fn static_path_allowed(rel: &std::path::Path) -> bool {
    use std::path::Component;
    rel.components().all(|c| match c {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            !name.starts_with('.') || name == ".well-known"
        }
        Component::CurDir => true,
        _ => false,
    })
}

pub fn web_asset_content_type(ext: &str) -> Option<&'static str> {
    match ext {
        "css" => Some("text/css; charset=utf-8"),
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

/// The `Content-Type` of a file served from `FUSE_STATIC_DIR`, by lowercase extension. Only text
/// formats are listed: responses are built as strings, so a binary file is not served.
pub fn static_content_type(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "svg" => "image/svg+xml",
        "xml" => "application/xml; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    }
}

/// Puts `<!DOCTYPE html>` in front of an HTML response whose root element is `<html>`, so the
/// browser does not fall back to quirks mode. Fragments (HTMX partials) are left alone.
pub fn with_doctype(body: String) -> String {
    let is_document = body
        .strip_prefix("<html")
        .is_some_and(|rest| rest.starts_with(['>', ' ']));
    if is_document {
        format!("<!DOCTYPE html>{body}")
    } else {
        body
    }
}

/// Builds the value of an imported web asset from its file stem, lowercase extension and contents.
pub fn build_web_asset(stem: &str, ext: &str, text: String) -> Option<WebAsset> {
    let content_type = web_asset_content_type(ext)?;
    let digest = Sha256::digest(text.as_bytes());
    let mut hash = String::new();
    for byte in digest.iter().take(5) {
        hash.push_str(&format!("{byte:02x}"));
    }
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let integrity = format!(
        "sha384-{}",
        base64_encode(Sha384::digest(text.as_bytes()).as_slice())
    );
    Some(WebAsset {
        url: format!("{WEB_ASSET_PREFIX}/{stem}.{hash}.{ext}"),
        integrity,
        text,
        content_type: content_type.to_string(),
    })
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

static WEB_ASSETS: OnceLock<RwLock<HashMap<String, WebAsset>>> = OnceLock::new();

/// Replaces the set of web assets the HTTP runtime serves. Both backends call this when a program
/// is loaded, with the assets that program imports.
pub fn register_web_assets<'a>(assets: impl IntoIterator<Item = &'a WebAsset>) {
    let map: HashMap<String, WebAsset> = assets
        .into_iter()
        .map(|asset| (asset.url.clone(), asset.clone()))
        .collect();
    let lock = WEB_ASSETS.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = map;
    }
}

/// A response for a request under the web asset prefix.
pub struct WebAssetResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub immutable: bool,
    pub head_only: bool,
}

/// `Some` for a known asset (`200`) or an unknown path under the prefix (`404`); `None` for any
/// other path or any method but `GET`/`HEAD`.
pub fn serve_web_asset(method: &str, path: &str) -> Option<WebAssetResponse> {
    let under_prefix = path
        .strip_prefix(WEB_ASSET_PREFIX)
        .is_some_and(|rest| rest.starts_with('/'));
    if !under_prefix || (method != "GET" && method != "HEAD") {
        return None;
    }
    let lock = WEB_ASSETS.get_or_init(|| RwLock::new(HashMap::new()));
    let guard = lock.read().ok()?;
    if guard.is_empty() {
        // Without web asset imports the prefix is an ordinary path (RFC 0024).
        return None;
    }
    let found = guard.get(path).cloned();
    drop(guard);
    Some(match found {
        Some(asset) => WebAssetResponse {
            status: 200,
            content_type: asset.content_type,
            body: asset.text,
            immutable: true,
            head_only: method == "HEAD",
        },
        None => WebAssetResponse {
            status: 404,
            content_type: "text/plain; charset=utf-8".to_string(),
            body: "not found".to_string(),
            immutable: false,
            head_only: method == "HEAD",
        },
    })
}

/// Adds `Cache-Control` (and drops the body for `HEAD`) on a response built by a backend's
/// `http_response_with_type`, so both backends share one rendering of asset responses.
pub fn finish_web_asset_response(raw: String, immutable: bool, head_only: bool) -> String {
    let Some(line_end) = raw.find("\r\n") else {
        return raw;
    };
    let mut out = String::with_capacity(raw.len() + 64);
    out.push_str(&raw[..line_end + 2]);
    if immutable {
        out.push_str("Cache-Control: public, max-age=31536000, immutable\r\n");
    }
    let rest = &raw[line_end + 2..];
    if head_only {
        match rest.find("\r\n\r\n") {
            Some(split) => out.push_str(&rest[..split + 4]),
            None => out.push_str(rest),
        }
    } else {
        out.push_str(rest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_path_allowed_hides_dotfiles_and_traversal() {
        use std::path::Path;
        assert!(static_path_allowed(Path::new("assets/app.css")));
        assert!(static_path_allowed(Path::new(".well-known/security.txt")));
        assert!(!static_path_allowed(Path::new(".env")));
        assert!(!static_path_allowed(Path::new("sub/.git/config")));
        assert!(!static_path_allowed(Path::new("../secret")));
        assert!(!static_path_allowed(Path::new("/etc/passwd")));
    }

    #[test]
    fn base64_matches_reference_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn web_asset_url_is_content_addressed() {
        let a = build_web_asset("style", "css", "a{}".to_string()).unwrap();
        let b = build_web_asset("style", "css", "a{}".to_string()).unwrap();
        let c = build_web_asset("style", "css", "b{}".to_string()).unwrap();
        assert_eq!(a, b);
        assert_ne!(a.url, c.url);
        assert!(a.url.starts_with("/_assets/style."));
        assert!(a.url.ends_with(".css"));
        assert!(a.integrity.starts_with("sha384-"));
        assert!(build_web_asset("x", "png", String::new()).is_none());
    }

    #[test]
    fn prefix_is_not_reserved_without_web_assets() {
        // Registry state is process-global, so use a path no other test registers.
        register_web_assets(&[]);
        assert!(serve_web_asset("GET", "/_assets/anything.css").is_none());
        let asset = build_web_asset("a", "css", "a{}".to_string()).unwrap();
        register_web_assets([&asset]);
        assert_eq!(serve_web_asset("GET", &asset.url).unwrap().status, 200);
        assert_eq!(
            serve_web_asset("GET", "/_assets/other.css").unwrap().status,
            404
        );
        register_web_assets(&[]);
    }

    #[test]
    fn doctype_only_precedes_a_document_root() {
        assert_eq!(
            with_doctype("<html><body></body></html>".to_string()),
            "<!DOCTYPE html><html><body></body></html>"
        );
        assert_eq!(
            with_doctype("<html lang=\"en\"></html>".to_string()),
            "<!DOCTYPE html><html lang=\"en\"></html>"
        );
        assert_eq!(with_doctype("<div></div>".to_string()), "<div></div>");
        assert_eq!(
            with_doctype("<htmlx></htmlx>".to_string()),
            "<htmlx></htmlx>"
        );
    }

    #[test]
    fn static_content_types_cover_text_formats() {
        assert_eq!(static_content_type("svg"), "image/svg+xml");
        assert_eq!(static_content_type("mjs"), "text/javascript; charset=utf-8");
        assert_eq!(static_content_type("bin"), "text/plain; charset=utf-8");
    }

    #[test]
    fn head_response_keeps_headers_and_drops_body() {
        let raw = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_string();
        let out = finish_web_asset_response(raw, true, true);
        assert!(out.contains("Cache-Control: public"));
        assert!(out.ends_with("\r\n\r\n"));
    }
}
