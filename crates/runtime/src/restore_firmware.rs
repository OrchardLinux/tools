//! Which of Apple's firmware files a device's installed iOS came from: the
//! restore ramdisk has to be that version's, so that its kernel reads the
//! installed APFS and starts the installed Secure Enclave firmware.
//!
//! Apple publishes no list of its older firmware files; ipsw.me's does, and
//! is asked with the model and the build only. The file itself is Apple's,
//! from Apple's servers.
use orchard_cache::{http, Code, Error, Result};
use serde_json::Value;
use std::time::Duration;

const CATALOG: &str = "https://api.ipsw.me/v4";
const TIMEOUT: Duration = Duration::from_secs(20);

/// A restore firmware: its version and build, and where Apple serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restore {
    pub version: String,
    pub build: String,
    pub url: String,
}

/// The firmware of `product` (such as iPad7,5) with this build (21H461), or
/// where the device told only its version, the newest build of that version.
pub fn find(product: &str, build: Option<&str>, version: Option<&str>) -> Result<Restore> {
    let plain = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.'));
    if !plain(product) || !build.is_none_or(plain) {
        return Err(Error::new(Code::InvalidInput, format!("not a model and build: {product} {}", build.unwrap_or_default())));
    }
    let url = format!("{CATALOG}/device/{product}?type=ipsw");
    let network = |e: ureq::Error| Error::new(Code::Network, e.to_string()).context(&url);
    let mut response = http::agent(&url, TIMEOUT)?.get(&url).call().map_err(network)?;
    let body = response.body_mut().with_config().limit(4 << 20).read_to_vec().map_err(network)?;
    choose(&body, build, version).ok_or_else(|| {
        Error::new(Code::NotFound, format!("no restore firmware of {product} for iOS {} ({})", version.unwrap_or("?"), build.unwrap_or("build unknown")))
    })
}

/// The entry of the catalog's answer for this build, else this version.
fn choose(body: &[u8], build: Option<&str>, version: Option<&str>) -> Option<Restore> {
    let root: Value = serde_json::from_slice(body).ok()?;
    let entry = |f: &Value| -> Option<Restore> {
        let text = |key: &str| f.get(key).and_then(Value::as_str).map(str::to_owned);
        let found = Restore { version: text("version")?, build: text("buildid")?, url: text("url")? };
        // Only Apple's own servers.
        let host = found.url.strip_prefix("https://")?.split('/').next()?;
        (host.ends_with(".apple.com") || host.ends_with(".cdn-apple.com")).then_some(found)
    };
    let all: Vec<Restore> = root.get("firmwares")?.as_array()?.iter().filter_map(entry).collect();
    build
        .and_then(|build| all.iter().find(|f| f.build.eq_ignore_ascii_case(build)))
        .or_else(|| build.is_none().then(|| all.iter().find(|f| Some(f.version.as_str()) == version)).flatten())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"identifier":"iPad7,5","firmwares":[
        {"version":"17.7.11","buildid":"21H461","url":"https://updates.cdn-apple.com/a/iPad_17.7.11_21H461_Restore.ipsw"},
        {"version":"17.7.10","buildid":"21H450","url":"https://updates.cdn-apple.com/a/iPad_17.7.10_21H450_Restore.ipsw"},
        {"version":"17.7.9","buildid":"21H446","url":"https://elsewhere.example/iPad.ipsw"}]}"#;

    #[test]
    fn the_build_names_the_firmware_and_the_version_only_without_one() {
        let by_build = choose(ANSWER.as_bytes(), Some("21h450"), Some("17.7.11")).unwrap();
        assert_eq!((by_build.version.as_str(), by_build.build.as_str()), ("17.7.10", "21H450"));
        assert_eq!(choose(ANSWER.as_bytes(), None, Some("17.7.11")).unwrap().build, "21H461");
        // A build the list does not have is not replaced by the version's.
        assert!(choose(ANSWER.as_bytes(), Some("21H999"), Some("17.7.11")).is_none());
        // A file that is not on Apple's servers is not taken.
        assert!(choose(ANSWER.as_bytes(), Some("21H446"), None).is_none());
    }
}
