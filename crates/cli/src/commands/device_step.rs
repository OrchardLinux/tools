//! How a device is named in a step.

/// A device's name without its variant in brackets.
pub fn brief(name: &str) -> &str {
    name.split(" (").next().unwrap_or(name)
}
