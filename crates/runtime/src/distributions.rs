//! The systems the app offers: orchard's list (`distributions.toml`),
//! published with every build of orchard, so a new system or channel
//! reaches every app without a new app. Each system is a repository's
//! GitHub releases, and names its channels as it likes: `from` says what is
//! behind one, `"releases"` (its latest release) or `"main"` (the build its
//! `dev` release names in latest.json, as orchard's own dev builds); `title`
//! and `description` are shown as they are. Without `from`, `dev` and `edge`
//! are main and every other name is releases. One repository can hold several
//! systems: an entry's `tags` is a tag prefix (`debian-v`), and its latest
//! release is then the newest published one whose tag starts with it; such
//! an entry has no channel from main (one is ignored). An entry's `formerly` lists ids
//! the system had before (`formerly = ["minimal-linux"]`): a link, a script
//! or `orchard install NAME` that gives one still finds the system, and its
//! current `id` is what is shown and recorded from then on. No id, current
//! or former, may name two systems. An entry's `architectures` lists the
//! ones it has (`["aarch64"]`; without it, both), and `unavailable` says
//! why for each other one (`unavailable = { armv7 = "…" }`): the app and
//! `orchard install` show it on such a device as not available, with that
//! line, and never install it there.
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{Channel, Offer, Orchard, System, Unavailable};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
/// How an index set from the list is written until it is read.
const PREFIX: &str = "system:";
/// Where a channel's build comes from, as the list says it.
const MAIN: &str = "main";
const RELEASES: &str = "releases";
/// The most of a repository's release list read.
const RELEASES_LIMIT: u64 = 8 << 20;

/// One system of the list, with what the app draws for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    pub system: System,
    /// `OrchardLinux/omarchy-a`.
    pub repository: String,
    /// The tag prefix of this system's releases in a repository that holds
    /// several (`debian-v`); None: the repository's latest release.
    pub tags: Option<String>,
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
        let tags = text("tags");
        if tags.as_deref().is_some_and(|t| !plain_tag(t)) {
            return Err(format("an entry's tags is not a plain tag prefix"));
        }
        // In order, the first the default; each with the orchard it gets
        // (dev where it says nothing).
        let channels: Vec<Offer> = row
            .get("channels")
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(toml::Value::as_table)
                    .filter_map(|c| {
                        let word = |key: &str| c.get(key).and_then(toml::Value::as_str).map(str::trim).filter(|w| !w.is_empty());
                        let name = word("name")?;
                        let newest = match c.get("from").map(toml::Value::as_str) {
                            None => Channel::parse(name)?.is_newest(),
                            Some(Some(MAIN)) => true,
                            Some(Some(RELEASES)) => false,
                            // From somewhere a newer app knows.
                            Some(_) => return None,
                        };
                        let channel = Channel::new(name, newest)?;
                        let orchard = match c.get("orchard").and_then(toml::Value::as_str) {
                            None => Orchard::Dev,
                            Some(o) => Orchard::parse(o)?,
                        };
                        // A tag prefix names releases only: no newest build.
                        (tags.is_none() || !newest).then(|| {
                            let offer = Offer::new(channel, orchard);
                            Offer { title: word("title").map_or(offer.title, str::to_owned), description: word("description").map(str::to_owned), ..offer }
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Ids it had before: they still find it (`find`).
        let formerly = match row.get("formerly") {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .and_then(|a| a.iter().map(|f| f.as_str().filter(|f| plain_id(f)).map(str::to_owned)).collect::<Option<Vec<_>>>())
                .ok_or_else(|| format(&format!("{id}'s formerly is not a list of plain names")))?,
        };
        if channels.is_empty() {
            continue;
        }
        let unavailable = unavailable(row, &name).ok_or_else(|| format(&format!("{id}'s architectures is not a list of names")))?;
        out.push(Distribution { system: System { id, name, channels, formerly, unavailable }, repository, tags, wordmark: text("wordmark").map(|w| w.trim().to_owned()) });
    }
    // Every id, current or former, names one system.
    let mut seen = std::collections::HashSet::new();
    for d in &out {
        for id in std::iter::once(&d.system.id).chain(&d.system.formerly) {
            if !seen.insert(id.as_str()) {
                return Err(format(&format!("{id} names more than one system")));
            }
        }
    }
    Ok(out)
}

/// Where an entry has no version: each architecture `architectures` leaves
/// out, with its `unavailable` line, or one that says so where the list
/// gives none (never silent). None: `architectures` is not a list of names.
fn unavailable(row: &toml::Table, name: &str) -> Option<Unavailable> {
    let Some(listed) = row.get("architectures") else { return Some(Unavailable::default()) };
    let listed: Vec<&str> = listed.as_array()?.iter().map(toml::Value::as_str).collect::<Option<_>>()?;
    let line = |architecture: &str, bits: &str| {
        let given = row.get("unavailable").and_then(|u| u.get(architecture)).and_then(toml::Value::as_str).map(str::trim).filter(|l| !l.is_empty());
        (!listed.contains(&architecture)).then(|| given.map_or_else(|| format!("{name} has no {bits} ARM version."), str::to_owned))
    };
    Some(Unavailable { aarch64: line("aarch64", "64-bit"), armv7: line("armv7", "32-bit") })
}

/// The system `id` names in the list: by its id, or one it had before.
pub fn find<'a>(list: &'a [Distribution], id: &str) -> Option<&'a Distribution> {
    list.iter().find(|d| d.system.is(id))
}

/// A system's id as `orchard install NAME` takes it: lowercase letters,
/// digits and dashes.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The list from the chosen Orchard's build.
pub fn fetch(executor: &crate::exec::Executor) -> Result<Vec<Distribution>> {
    let path = executor.orchard_file("distributions.toml").map_err(|e| e.context("orchard's list of systems"))?;
    let text = std::fs::read_to_string(&path).map_err(|e| Error::from(e).context(path.display()))?;
    parse(&text)
}

/// The index of a system's channel, as the executor keeps it until the
/// release is read ([`resolve`]): where it comes from, not what it is called.
pub fn index_ref(repository: &str, tags: Option<&str>, channel: Channel) -> String {
    let from = if channel.is_newest() { MAIN } else { RELEASES };
    match tags {
        Some(tags) => format!("{PREFIX}{repository}@{tags}#{from}"),
        None => format!("{PREFIX}{repository}#{from}"),
    }
}

/// A tag or tag prefix that goes into a URL as it is.
fn plain_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The tag of the newest published release (no draft, no prerelease) whose
/// tag starts with `tags`, in a GitHub API release list.
fn newest_tagged(list: &[u8], tags: &str) -> Result<Option<String>> {
    let doc: serde_json::Value = serde_json::from_slice(list).map_err(|_| Error::new(Code::Format, "the release list is not JSON"))?;
    let releases = doc.as_array().ok_or_else(|| Error::new(Code::Format, "the release list is not a list"))?;
    Ok(releases
        .iter()
        .filter(|r| r["draft"].as_bool() == Some(false) && r["prerelease"].as_bool() == Some(false))
        .filter_map(|r| Some((r["tag_name"].as_str()?, r["published_at"].as_str()?)))
        .filter(|(tag, _)| tag.starts_with(tags) && plain_tag(tag))
        // RFC 3339 times in UTC sort as text.
        .max_by_key(|(_, published)| *published)
        .map(|(tag, _)| tag.to_owned()))
}

/// Where an index is: a URL or file as given, or a system's channel looked
/// up now (the dev release names main's newest build in latest.json).
pub fn resolve(index: &str) -> Result<String> {
    let Some(rest) = index.strip_prefix(PREFIX) else { return Ok(index.to_owned()) };
    let (repository, from) = rest.split_once('#').unwrap_or((rest, RELEASES));
    let (repository, tags) = match repository.split_once('@') {
        Some((repository, tags)) => (repository, Some(tags)),
        None => (repository, None),
    };
    let releases = format!("https://github.com/{repository}/releases");
    if let Some(tags) = tags {
        if from == MAIN {
            return Err(Error::new(Code::Unsupported, format!("{repository}'s {tags}* releases have no build of main")));
        }
        let url = format!("https://api.github.com/repos/{repository}/releases?per_page=100");
        let network = |e: ureq::Error| Error::new(Code::Network, e.to_string()).context(format!("{repository}'s releases"));
        let mut response = orchard_cache::http::agent(&url, TIMEOUT)?
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(network)?;
        let list = response.body_mut().with_config().limit(RELEASES_LIMIT).read_to_vec().map_err(network)?;
        let tag = newest_tagged(&list, tags)?.ok_or_else(|| Error::new(Code::NotFound, format!("{repository} has no published {tags}* release")))?;
        return Ok(format!("{releases}/download/{tag}/index.toml"));
    }
    match from {
        MAIN => {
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
name = "Minimal Alpine"
repository = "OrchardLinux/alpine"
channels = [{ name = "stable", orchard = "latest" }]
"#;

    #[test]
    fn a_system_for_one_architecture_says_why_not_the_other() {
        let fedora = "[[distribution]]\nid = \"fedora\"\nname = \"Fedora Remix\"\nrepository = \"OrchardLinux/fedora\"\n\
            channels = [{ name = \"stable\" }]\narchitectures = [\"aarch64\"]\n";
        let why = "Fedora has no 32-bit ARM version.";
        let list = parse(&format!("{LIST}{fedora}unavailable = {{ armv7 = \"{why}\" }}\n")).unwrap();
        assert_eq!(list[0].system.unavailable, Unavailable::default(), "both, where it says nothing");
        assert_eq!(list[2].system.unavailable, Unavailable { aarch64: None, armv7: Some(why.into()) });
        // Without its line it still says so.
        let list = parse(&format!("{LIST}{fedora}")).unwrap();
        assert_eq!(list[2].system.unavailable.armv7.as_deref(), Some("Fedora Remix has no 32-bit ARM version."));
        assert!(parse(&format!("{LIST}{}", fedora.replace("[\"aarch64\"]", "\"aarch64\""))).is_err());
    }

    #[test]
    fn the_list_reads_in_its_order_with_channels_and_wordmark() {
        let list = parse(LIST).unwrap();
        assert_eq!(list.iter().map(|d| d.system.id.as_str()).collect::<Vec<_>>(), ["omarchy-a", "minimal-linux"]);
        assert_eq!(list[0].system.channels, [Offer::new(Channel::Stable, Orchard::Dev), Offer::new(Channel::Dev, Orchard::Dev)]);
        assert_eq!(list[1].system.channels, [Offer::new(Channel::Stable, Orchard::Latest)]);
        assert_eq!(list[0].wordmark.as_deref(), Some("<svg/>"));
        assert!(parse("schema = 2\n").is_err());
    }

    #[test]
    fn a_system_is_found_by_its_id_or_one_it_had_before() {
        // Without formerly: none.
        let list = parse(LIST).unwrap();
        assert!(list.iter().all(|d| d.system.formerly.is_empty()));
        let renamed = LIST.replace("id = \"minimal-linux\"", "id = \"alpine\"\nformerly = [\"minimal-linux\"]");
        let list = parse(&renamed).unwrap();
        assert_eq!(list[1].system.formerly, ["minimal-linux"]);
        // Its id and its former id both find it; the id is the one it goes by.
        assert_eq!(find(&list, "alpine").map(|d| d.system.id.as_str()), Some("alpine"));
        assert_eq!(find(&list, "minimal-linux").map(|d| d.system.id.as_str()), Some("alpine"));
        assert_eq!(find(&list, "omarchy-a").map(|d| d.system.id.as_str()), Some("omarchy-a"));
        assert!(find(&list, "debian").is_none());
    }

    #[test]
    fn an_id_never_names_two_systems() {
        // A former id that is another system's id, or another's former id, or not a plain name.
        let taken = LIST.replace("id = \"minimal-linux\"", "id = \"alpine\"\nformerly = [\"omarchy-a\"]");
        assert!(parse(&taken).unwrap_err().to_string().contains("omarchy-a names more than one system"));
        let twice = LIST.replace("id = \"minimal-linux\"", "id = \"alpine\"\nformerly = [\"old\"]").replace("id = \"omarchy-a\"", "id = \"omarchy-a\"\nformerly = [\"old\"]");
        assert!(parse(&twice).is_err());
        assert!(parse(&LIST.replace("id = \"minimal-linux\"", "id = \"alpine\"\nformerly = \"minimal-linux\"")).is_err());
        assert!(parse(&LIST.replace("id = \"minimal-linux\"", "id = \"alpine\"\nformerly = [\"Minimal Linux\"]")).is_err());
    }

    #[test]
    fn edge_is_a_channel_of_its_own_name() {
        let list = parse(&LIST.replace(r#"{ name = "dev" }"#, r#"{ name = "edge" }"#)).unwrap();
        let system = &list[0].system;
        assert_eq!(system.channels[1], Offer::new(Channel::Edge, Orchard::Dev));
        assert_eq!(system.channels.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Stable", "Edge"]);
        // A link or a terminal that says dev gets the same build, edge.
        assert_eq!(system.pick(Some(Channel::Dev)), Channel::Edge);
        assert_eq!(parse(LIST).unwrap()[0].system.pick(Some(Channel::Edge)), Channel::Dev);
        assert_eq!(index_ref("OrchardLinux/omarchy-a", None, Channel::Edge), "system:OrchardLinux/omarchy-a#main");
    }

    #[test]
    fn a_system_names_its_channels_as_it_likes() {
        let own = LIST.replace(
            r#"[{ name = "stable", orchard = "dev" }, { name = "dev" }]"#,
            r#"[{ name = "ultrastable", from = "releases" }, { name = "stable", from = "main", title = "Stable-ish", description = "Tried by a few people" }, { name = "x", from = "elsewhere" }]"#,
        );
        let list = parse(&own).unwrap();
        let system = &list[0].system;
        assert_eq!(system.channels.iter().map(|o| (o.title.as_str(), o.description.as_deref(), o.channel.is_newest())).collect::<Vec<_>>(), [("Ultrastable", None, false), ("Stable-ish", Some("Tried by a few people"), true)]);
        // Asked for by its name, it is this system's own: here a build of main.
        let stable = system.named(Channel::parse("stable").unwrap()).unwrap();
        assert_eq!(index_ref("OrchardLinux/omarchy-a", None, stable), "system:OrchardLinux/omarchy-a#main");
        assert_eq!(system.pick(None).name(), "ultrastable");
        assert_eq!(system.named(Channel::Edge), None, "nothing stands in for a channel it doesn't have");
    }

    #[test]
    fn stable_is_the_latest_release_and_other_indexes_stay_as_given() {
        let index = index_ref("OrchardLinux/alpine", None, Channel::Stable);
        assert_eq!(resolve(&index).unwrap(), "https://github.com/OrchardLinux/alpine/releases/latest/download/index.toml");
        assert_eq!(resolve("file:///tmp/index.toml").unwrap(), "file:///tmp/index.toml");
    }

    #[test]
    fn a_tag_prefix_names_one_system_of_a_repository() {
        let list = parse(&format!("{LIST}tags = \"debian-v\"\n").replace("channels = [{ name = \"stable\", orchard = \"latest\" }]", "channels = [{ name = \"stable\", orchard = \"latest\" }, { name = \"edge\" }]")).unwrap();
        assert_eq!(list[0].tags, None);
        assert_eq!(list[1].tags.as_deref(), Some("debian-v"));
        assert_eq!(list[1].system.channels, [Offer::new(Channel::Stable, Orchard::Latest)], "no edge for a tag prefix");
        assert!(parse(&format!("{LIST}tags = \"../x\"\n")).is_err());
        assert_eq!(index_ref("OrchardLinux/alpine", Some("debian-v"), Channel::Stable), "system:OrchardLinux/alpine@debian-v#releases");
        let err = resolve("system:OrchardLinux/alpine@debian-v#main").unwrap_err();
        assert_eq!(err.code, Code::Unsupported);
    }

    #[test]
    fn stable_with_a_tag_prefix_is_its_newest_published_release() {
        let list = serde_json::json!([
            {"tag_name": "debian-v0.3.0", "draft": false, "prerelease": true, "published_at": "2026-12-14T09:00:00Z"},
            {"tag_name": "debian-v0.2.0", "draft": true, "prerelease": false, "published_at": null},
            {"tag_name": "v0.9.0", "draft": false, "prerelease": false, "published_at": "2026-12-14T08:00:00Z"},
            {"tag_name": "debian-v0.1.1", "draft": false, "prerelease": false, "published_at": "2026-12-13T10:00:00Z"},
            {"tag_name": "debian-v0.1.0", "draft": false, "prerelease": false, "published_at": "2026-12-12T10:00:00Z"}
        ])
        .to_string();
        assert_eq!(newest_tagged(list.as_bytes(), "debian-v").unwrap().as_deref(), Some("debian-v0.1.1"));
        assert_eq!(newest_tagged(list.as_bytes(), "v").unwrap().as_deref(), Some("v0.9.0"));
        assert_eq!(newest_tagged(list.as_bytes(), "fedora-v").unwrap(), None);
        assert!(newest_tagged(b"{}", "v").is_err());
    }
}
