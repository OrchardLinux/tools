//! The systems the app offers: orchard's list (`distributions.toml`),
//! published with every build of orchard, so a new system or channel
//! reaches every app without a new app. Each system is a repository's
//! GitHub releases: `stable` is its latest release, `dev` (or `edge`, as the
//! system names it) the build its `dev` release names (latest.json), as
//! orchard's own dev builds.
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{Channel, Offer, Orchard, System};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
/// How an index set from the list is written until it is read.
const PREFIX: &str = "system:";

/// One system of the list, with what the app draws for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    pub system: System,
    /// `OrchardLinux/omarchy-a`.
    pub repository: String,
    /// Drawn on the device while it starts.
    pub wordmark: Option<String>,
}

/// orchard's list as published (schema 1), in its order.
pub fn parse(text: &str) -> Result<Vec<Distribution>> {
    let format = |m: &str| Error::new(Code::Format, format!("orchard's list of systems: {m}"));
    let doc: toml::Table = toml::from_str(text).map_err(|e| format(e.message()))?;
    if doc.get("schema").and_then(toml::Value::as_integer) != Some(1) {
        return Err(format("this app is out of date: update it"));
    }
    let rows = doc.get("distribution").and_then(toml::Value::as_array).ok_or_else(|| format("no [[distribution]]"))?;
    let mut out = Vec::new();
    for row in rows {
        let row = row.as_table().ok_or_else(|| format("an entry is not a table"))?;
        let text = |key: &str| row.get(key).and_then(toml::Value::as_str).map(str::to_owned);
        let (Some(id), Some(name), Some(repository)) = (text("id"), text("name"), text("repository")) else {
            return Err(format("an entry lacks its id, name or repository"));
        };
        // In order, the first the default; each with the orchard it gets
        // (dev where it says nothing).
        let channels: Vec<Offer> = row
            .get("channels")
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(toml::Value::as_table)
                    .filter_map(|c| {
                        let channel = c.get("name").and_then(toml::Value::as_str).and_then(Channel::parse)?;
                        let orchard = match c.get("orchard").and_then(toml::Value::as_str) {
                            None => Orchard::Dev,
                            Some(o) => Orchard::parse(o)?,
                        };
                        Some(Offer { channel, orchard })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if channels.is_empty() {
            continue;
        }
        out.push(Distribution { system: System { id, name, channels }, repository, wordmark: text("wordmark").map(|w| w.trim().to_owned()) });
    }
    Ok(out)
}

/// The list from the chosen Orchard's build.
pub fn fetch(executor: &crate::exec::Executor) -> Result<Vec<Distribution>> {
    let path = executor.orchard_file("distributions.toml").map_err(|e| e.context("orchard's list of systems"))?;
    let text = std::fs::read_to_string(&path).map_err(|e| Error::from(e).context(path.display()))?;
    parse(&text)
}

/// The index of a system's channel, as the executor keeps it until the
/// release is read ([`resolve`]).
pub fn index_ref(repository: &str, channel: Channel) -> String {
    format!("{PREFIX}{repository}#{}", channel.name())
}

/// Where an index is: a URL or file as given, or a system's channel looked
/// up now (the dev channel names its newest build in latest.json).
pub fn resolve(index: &str) -> Result<String> {
    let Some(rest) = index.strip_prefix(PREFIX) else { return Ok(index.to_owned()) };
    let (repository, channel) = rest.split_once('#').unwrap_or((rest, "stable"));
    let releases = format!("https://github.com/{repository}/releases");
    match Channel::parse(channel) {
        Some(c) if c.is_newest() => {
            let url = format!("{releases}/download/dev/latest.json");
            let mut http = orchard_cache::http::pointer(|| Http::probe(&url, TIMEOUT)).map_err(|e| e.context(format!("{repository}'s newest build")))?;
            let size = http.size() as usize;
            if size > 64 << 10 {
                return Err(Error::new(Code::Format, format!("{url} is larger than expected")));
            }
            let doc: serde_json::Value =
                serde_json::from_slice(&http.fetch(0, size)?).map_err(|_| Error::new(Code::Format, format!("{url} is not JSON")))?;
            let name = doc["name"].as_str().unwrap_or_default();
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
                return Err(Error::new(Code::Format, format!("{url} names no build")));
            }
            Ok(format!("{releases}/download/{name}/index.toml"))
        }
        _ => Ok(format!("{releases}/latest/download/index.toml")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"schema = 1
[[distribution]]
id = "omarchy-a"
name = "Omarchy A"
repository = "OrchardLinux/omarchy-a"
channels = [{ name = "stable", orchard = "dev" }, { name = "dev" }]
wordmark = '''
<svg/>
'''
[[distribution]]
id = "minimal-linux"
name = "Minimal Linux"
repository = "OrchardLinux/minimal-linux"
channels = [{ name = "stable", orchard = "latest" }]
"#;

    #[test]
    fn the_list_reads_in_its_order_with_channels_and_wordmark() {
        let list = parse(LIST).unwrap();
        assert_eq!(list.iter().map(|d| d.system.id.as_str()).collect::<Vec<_>>(), ["omarchy-a", "minimal-linux"]);
        assert_eq!(list[0].system.channels, [Offer { channel: Channel::Stable, orchard: Orchard::Dev }, Offer { channel: Channel::Dev, orchard: Orchard::Dev }]);
        assert_eq!(list[1].system.channels, [Offer { channel: Channel::Stable, orchard: Orchard::Latest }]);
        assert_eq!(list[0].wordmark.as_deref(), Some("<svg/>"));
        assert!(parse("schema = 2\n").is_err());
    }

    #[test]
    fn edge_is_a_channel_of_its_own_name() {
        let list = parse(&LIST.replace(r#"{ name = "dev" }"#, r#"{ name = "edge" }"#)).unwrap();
        let system = &list[0].system;
        assert_eq!(system.channels[1], Offer { channel: Channel::Edge, orchard: Orchard::Dev });
        assert_eq!(system.channels.iter().map(|o| o.channel.label()).collect::<Vec<_>>(), ["Stable", "Edge"]);
        // A link or a terminal that says dev gets the same build, edge.
        assert_eq!(system.pick(Some(Channel::Dev)), Channel::Edge);
        assert_eq!(parse(LIST).unwrap()[0].system.pick(Some(Channel::Edge)), Channel::Dev);
        assert_eq!(index_ref("OrchardLinux/omarchy-a", Channel::Edge), "system:OrchardLinux/omarchy-a#edge");
    }

    #[test]
    fn stable_is_the_latest_release_and_other_indexes_stay_as_given() {
        let index = index_ref("OrchardLinux/minimal-linux", Channel::Stable);
        assert_eq!(resolve(&index).unwrap(), "https://github.com/OrchardLinux/minimal-linux/releases/latest/download/index.toml");
        assert_eq!(resolve("file:///tmp/index.toml").unwrap(), "file:///tmp/index.toml");
    }
}
