# Orchard's copy of nusb 0.2.9

Unchanged from crates.io except that every `target_os = "macos"` also takes
`target_os = "ios"`, in the sources and in Cargo.toml: a jailbroken iPhone has
the same IOKit USB classes and plug-in interfaces as a Mac.

Trimmed to what the build uses: the examples, the CI files, the nested `.cargo/` and `.gitignore` are removed.
