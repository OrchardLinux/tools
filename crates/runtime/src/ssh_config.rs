//! Plain `ssh` to Orchard systems on USB, for any number of devices: each
//! device this computer installed (or gave SSH access) gets a short name,
//! `ipad`, `iphone`, `ipad-2`, kept for that unit through reinstalls, and an
//! entry in `~/.ssh/orchard.conf` (included from `~/.ssh/config`) that
//! signs in with Orchard's key, checks the host key kept for that unit, and
//! reaches the device through `orchard net-proxy --unit`, since every
//! system has the same address. `ssh USER@172.16.42.1` reaches the one
//! device that is connected.
use orchard_cache::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The address every Orchard system has on its USB network.
pub const ADDRESS: &str = "172.16.42.1";
const INCLUDE: &str = "Include ~/.ssh/orchard.conf";

/// One device's name, user and unit.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    user: String,
}

/// The kind a name starts with, from the model or product (`iPad7,5`,
/// `iPhone 8 Plus`, `Apple TV 4K`).
pub fn kind(model: &str) -> &'static str {
    let model = model.to_ascii_lowercase().replace(' ', "");
    ["iphone", "ipad", "ipod", "appletv"].into_iter().find(|k| model.starts_with(k)).unwrap_or("device")
}

/// The names this computer gave, by unit: `UNIT NAME USER` lines.
fn read(file: &Path) -> BTreeMap<String, Entry> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (unit, name, user) = (words.next()?, words.next()?, words.next()?);
            Some((unit.to_owned(), Entry { name: name.to_owned(), user: user.to_owned() }))
        })
        .collect()
}

/// The unit's name: the one it has, else the kind with the lowest number
/// free (`ipad`, then `ipad-2`).
fn name_for(names: &BTreeMap<String, Entry>, unit: &str, kind: &str) -> String {
    if let Some(entry) = names.get(unit) {
        return entry.name.clone();
    }
    let taken = |n: &str| names.values().any(|e| e.name == n);
    (1..)
        .map(|i| if i == 1 { kind.to_owned() } else { format!("{kind}-{i}") })
        .find(|n| !taken(n))
        .expect("a free name")
}

/// The `ssh` configuration for the named devices and the address itself.
fn config(names: &BTreeMap<String, Entry>, key: &Path, hosts: &Path, orchard: Option<&Path>) -> String {
    let quoted = |p: &Path| format!("\"{}\"", p.display());
    let proxy = |unit: &str| {
        orchard.map(|o| format!("    ProxyCommand {} net-proxy --unit {unit} %h %p\n", quoted(o).replace('%', "%%"))).unwrap_or_default()
    };
    let mut out = String::from("# Written by Orchard: its systems on USB. Orchard rewrites this file.\n");
    for (unit, entry) in names {
        out += &format!(
            "\nHost {name}\n    HostName {ADDRESS}\n    User {user}\n    IdentityFile {key}\n    HostKeyAlias orchard-{unit}\n    CheckHostIP no\n    UserKnownHostsFile {hosts}\n    StrictHostKeyChecking accept-new\n{proxy}",
            name = entry.name,
            user = entry.user,
            key = quoted(key),
            hosts = quoted(hosts),
            proxy = proxy(unit),
        );
    }
    // The address alone: whichever one device is connected. Its host key
    // isn't one this computer can know beforehand (any of the units), so it
    // is checked by the named entries, not here.
    out += &format!(
        "\nHost {ADDRESS}\n    IdentityFile {key}\n    UserKnownHostsFile /dev/null\n    StrictHostKeyChecking no\n    LogLevel ERROR\n{proxy}",
        key = quoted(key),
        proxy = proxy("any"),
    );
    out
}

/// `config` with the Include line first, once.
fn with_include(config: &str) -> Option<String> {
    if config.lines().any(|l| l.trim() == INCLUDE) {
        return None;
    }
    Some(format!("{INCLUDE}\n\n{config}"))
}

/// The orchard command `ssh` runs to reach a device: the one on PATH or in
/// ~/.local/bin (the installer's), else this program if it is orchard.
fn orchard_program(home: &Path) -> Option<PathBuf> {
    let installed = std::env::var_os("ORCHARD_BIN").map(PathBuf::from).unwrap_or_else(|| home.join(".local/bin")).join("orchard");
    if installed.is_file() {
        return Some(installed);
    }
    std::env::current_exe().ok().filter(|p| p.file_stem().is_some_and(|s| s == "orchard"))
}

fn private(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).context(path.display())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).context(path.display())?;
    }
    Ok(())
}

/// After an install with SSH or `orchard ssh-access`: names the unit (or
/// keeps its name), and writes `~/.ssh/orchard.conf` and the Include line.
/// Returns the name, for `ssh USER@NAME`.
pub fn add(cache: &Path, unit: &str, model: &str, user: &str) -> Result<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| orchard_cache::Error::new(orchard_cache::Code::NotFound, "no home directory"))?;
    add_in(cache, &home, unit, model, user, orchard_program(&home).as_deref())
}

fn add_in(cache: &Path, home: &Path, unit: &str, model: &str, user: &str, orchard: Option<&Path>) -> Result<String> {
    let dir = crate::ssh_keys::directory(cache)?;
    let file = dir.join("names");
    let mut names = read(&file);
    let name = name_for(&names, unit, kind(model));
    names.insert(unit.to_owned(), Entry { name: name.clone(), user: user.to_owned() });
    private(&file, &names.iter().map(|(u, e)| format!("{u} {} {}\n", e.name, e.user)).collect::<String>())?;
    let ssh = home.join(".ssh");
    std::fs::create_dir_all(&ssh).context(ssh.display())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).context(ssh.display())?;
    }
    private(&ssh.join("orchard.conf"), &config(&names, &dir.join("id_ed25519"), &dir.join("known_hosts"), orchard))?;
    let user_config = ssh.join("config");
    let existing = std::fs::read_to_string(&user_config).unwrap_or_default();
    if let Some(text) = with_include(&existing) {
        private(&user_config, &text)?;
    }
    Ok(name)
}

/// The name `add` will give a unit, before the install writes it: its kept
/// name, else the kind's next free one. With the unit not known yet (DFU
/// mode tells no serial number), only where that is certain: no device of
/// this kind has a name yet. None: `ssh USER@ADDRESS` is what to show.
pub fn coming(cache: &Path, unit: Option<&str>, model: &str) -> Option<String> {
    let names = crate::ssh_keys::directory(cache).map(|d| read(&d.join("names"))).unwrap_or_default();
    coming_in(&names, unit, model)
}

/// [`coming`] for the device an install is on (its unit from the serial
/// number, where recovery mode told it).
pub fn coming_for(executor: &crate::exec::Executor, device: &orchard_flow::Device) -> Option<String> {
    let unit = executor.serial_number(&device.id.0).map(|serial| crate::ssh_keys::unit(&serial));
    coming(executor.cache(), unit.as_deref(), &device.name)
}

fn coming_in(names: &BTreeMap<String, Entry>, unit: Option<&str>, model: &str) -> Option<String> {
    let kind = kind(model);
    match unit {
        Some(unit) => Some(name_for(names, unit, kind)),
        None => {
            let ours = |n: &str| n == kind || n.strip_prefix(kind).and_then(|r| r.strip_prefix('-')).is_some_and(|r| r.parse::<u32>().is_ok());
            (!names.values().any(|e| ours(&e.name))).then(|| kind.to_owned())
        }
    }
}

/// Every name this computer gave, for `orchard net-proxy`'s message.
pub fn names(cache: &Path) -> Vec<String> {
    crate::ssh_keys::directory(cache).map(|d| read(&d.join("names")).into_values().map(|e| e.name).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_short_and_kept_through_reinstalls() {
        let dir = tempfile::tempdir().unwrap();
        let (cache, home) = (dir.path().join("cache"), dir.path().join("home"));
        let add = |unit, model| add_in(&cache, &home, unit, model, "tablet", Some(Path::new("/o/orchard"))).unwrap();
        assert_eq!(add("aaaaaaaaaaaa", "iPad7,5"), "ipad");
        assert_eq!(add("bbbbbbbbbbbb", "iPad6,11"), "ipad-2");
        assert_eq!(add("cccccccccccc", "iPhone 8 Plus (Global)"), "iphone");
        assert_eq!(kind("iPod touch (7th generation)"), "ipod");
        assert_eq!(kind("iPod9,1"), "ipod");
        assert_eq!(kind("Apple TV 4K (1st generation)"), "appletv");
        assert_eq!(kind("AppleTV6,2"), "appletv");
        // A reinstall of the first iPad keeps its name.
        assert_eq!(add("aaaaaaaaaaaa", "iPad7,5"), "ipad");
        let conf = std::fs::read_to_string(home.join(".ssh/orchard.conf")).unwrap();
        assert!(conf.contains("Host ipad-2\n    HostName 172.16.42.1\n    User tablet\n"), "{conf}");
        assert!(conf.contains("HostKeyAlias orchard-bbbbbbbbbbbb"), "{conf}");
        assert!(conf.contains("ProxyCommand \"/o/orchard\" net-proxy --unit bbbbbbbbbbbb %h %p"), "{conf}");
        assert!(conf.contains("Host 172.16.42.1\n"), "{conf}");
        assert!(conf.contains("net-proxy --unit any %h %p"), "{conf}");
        assert_eq!(conf.matches("\nHost ").count(), 4, "{conf}");
    }

    #[test]
    fn the_include_line_goes_first_once_and_keeps_the_users_config() {
        let dir = tempfile::tempdir().unwrap();
        let (cache, home) = (dir.path().join("cache"), dir.path().join("home"));
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/config"), "Host work\n    User me\n").unwrap();
        for unit in ["aaaaaaaaaaaa", "bbbbbbbbbbbb"] {
            add_in(&cache, &home, unit, "iPad7,5", "tablet", None).unwrap();
        }
        let config = std::fs::read_to_string(home.join(".ssh/config")).unwrap();
        assert_eq!(config, "Include ~/.ssh/orchard.conf\n\nHost work\n    User me\n");
        let conf = std::fs::read_to_string(home.join(".ssh/orchard.conf")).unwrap();
        assert!(!conf.contains("ProxyCommand"), "no orchard command, no proxy: {conf}");
    }

    #[test]
    fn the_coming_name_is_the_one_add_gives_or_none_where_unsure() {
        let dir = tempfile::tempdir().unwrap();
        let (cache, home) = (dir.path().join("cache"), dir.path().join("home"));
        // Nothing named yet: the first iPad is ipad, unit known or not.
        assert_eq!(coming(&cache, None, "iPad7,5").as_deref(), Some("ipad"));
        assert_eq!(coming(&cache, Some("aaaaaaaaaaaa"), "iPad7,5").as_deref(), Some("ipad"));
        add_in(&cache, &home, "aaaaaaaaaaaa", "iPad7,5", "tablet", None).unwrap();
        // The same unit keeps its name; another one gets the next.
        assert_eq!(coming(&cache, Some("aaaaaaaaaaaa"), "iPad7,5").as_deref(), Some("ipad"));
        assert_eq!(coming(&cache, Some("bbbbbbbbbbbb"), "iPad6,11").as_deref(), Some("ipad-2"));
        // An iPad of unknown unit may be that one again or a new one.
        assert_eq!(coming(&cache, None, "iPad6,11"), None);
        // No iPhone named yet: certain.
        assert_eq!(coming(&cache, None, "iPhone10,5").as_deref(), Some("iphone"));
    }

    #[test]
    fn kinds() {
        assert_eq!(kind("iPod9,1"), "ipod");
        assert_eq!(kind("iPhone10,5"), "iphone");
        assert_eq!(kind("iPad (6th generation)"), "ipad");
        assert_eq!(kind(""), "device");
    }
}
