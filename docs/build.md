# build

```sh
orchard build [DIRECTORY]
```

builds a project: a RAM payload, or in a distribution checkout its release.
In a Mesa or kernel tree it builds with that tree
([Mesa and kernel trees](#mesa-and-kernel-trees)). It touches no device. It decides what is needed, looks each part up in the
cache, and has orchard's recipes make what is missing; it assembles nothing
itself.

## Two kinds of project

`orchard.toml` in the directory says which:

```toml
name = "minimal-boot"      # a RAM payload: init and rootfs/ beside this file
[payload]
transport = false          # leave the USB session helper out (default: in)
modules = true             # stage the kernel's modules (default: no)
firmware = true            # the board's firmware is added when it is run
tools = []                 # the static tools it carries (default: all)
```

```toml
name = "minimal-linux"     # a distribution: its own script builds the release
[release]
build = "tools/build.py"   # relative to this file
selects-platform = true    # the script takes --platform
```

`tools` names the static tools a payload carries besides BusyBox, by their
names in orchard's RAM tools list (`boot/initramfs/recovery/ram-tools.toml`,
published with the tools), which says where each goes and with which mode;
e.g. `tools = ["dropbear", "dropbearkey", "iw", "wpa_supplicant"]`. A name the
list lacks is refused. Without `tools` a payload carries every tool the list
names. With the USB session helper (`transport`, on by default) `tools` has to
name `dropbear` and `dropbearkey`. A file under the project's `rootfs/` at a
tool's path still takes its place.

A directory without `orchard.toml` is a payload with the defaults. One with
only the older `payload.toml` or `distro.toml` is refused.

`orchard.local.toml`, in the directory or above it up to the repository's
root, holds a developer's own choices and is never committed:

```toml
device = "j71b"            # the board to build for
platform = "apple-16k"     # or the platform
kernel = "../linux"        # a kernel tree to build instead of orchard's
mesa = "../mesa"           # distributions: a Mesa tree to build the image's Mesa from
packages = "../packages"   # distributions: a checkout of OrchardLinux/packages; false: none
distribution = "../omarchy-a"  # in a Mesa tree: the distribution checkout it builds
```

`--kernel-tree` and the `kernel-tree` key, the older names of `--kernel` and
`kernel`, are still accepted.

## A RAM payload

`DIRECTORY/init` and, if there, `DIRECTORY/rootfs/` become an initramfs,
which is packed with the kernel, every board's device tree of one platform
and the loader into one image.

- **Which platform**: `--platform`, or `--device BOARD` (its platform), or
  `orchard.local.toml`, or the board attached in DFU or Pongo mode.
- **Which board's modules**: a payload carries one board's external
  modules: the chosen board's, else the platform's first.
- **Result**, in `DIRECTORY/out/PLATFORM/`:

| File | Is |
| --- | --- |
| `linux.bin` | the image to load |
| `pongo.bin` | the Pongo to load it through (not for the 32-bit boards) |
| `initramfs.cpio.gz` | the RAM filesystem alone |
| `build.json`, `linux.bin.json` | what the build and the image were made from |
| `commands.sh` | what the build ran, as plain commands |

`--explain` prints `commands.sh` instead of the result. Every line runs by
path with the variables the build gave it, without orchard.

Parts given finished bypass their recipe: `--kernel-dir DIR` (a staged
kernel, device trees and modules), `--busybox FILE`, `--loader FILE` (m1n1,
or on a 32-bit board its 32-bit build), `--pongo FILE`.

## A distribution's release

In a checkout with `[release]`, `build` runs the distribution's own script:

```
BUILD --version VERSION --output out/releases/VERSION --inputs FILE [--platform P …]
```

with `ORCHARD_CHECKOUT` (the orchard data), `ORCHARD_PYTHON`, and, when
given, `ORCHARD_PACKAGES`. `--version` names the release (default
`dev-DATE-TIME`); `--platform` is passed on when the script selects
platforms.

`--inputs FILE` hands over the orchard parts the release takes, which its
`orchard.toml` declares:

```toml
[release]
build = "tools/build.py"
inputs = ["kernel", "m1n1", "pongo", "tools"]
```

The parts are `kernel`, `m1n1`, `m1n1-armv7` (m1n1's 32-bit build),
`pongo` and `tools` (an older release's `cascadia` is left out); `build` gets
those that apply to the platforms built (from the cache, built, or the
dev build's; `--kernel DIR` builds the kernels from a tree) and writes them
as one document, `out/releases/VERSION.inputs.json`, in the form `orchard
inputs` writes (below). The script never runs this tool: run by itself,
it takes the same document from orchard's `orchard.inputs` with every
part given. Afterwards the release's index and manifest are checked against
the files they pin, and `out/releases/latest.json` names it, which is what
`orchard install` without a source installs.

The same document by hand, for a script run without `build`:

```sh
orchard inputs --output FILE [--platform P …]
```

writes one JSON document: per platform its kernel bundle and its boards
with their device trees, the shared m1n1, Pongo and static tools, the
revision of orchard's data, and under `produced` how each part was got.
With 32-bit platforms the document is that root's (`"architecture": "arm"`):
ARMv7 tools and m1n1's 32-bit builds. One document is one architecture.
`--kernel-dir P=DIR`, `--m1n1`, `--pongo`, `--tools DIR` give a part
finished; `--kernel DIR` builds the kernels from a tree.

`--packages DIR` (or `packages` in `orchard.local.toml`) is a checkout of
OrchardLinux/packages: the image's `[orchard]` packages are built from it
where it differs from the published repository.

`--mesa DIR` (or `mesa` in `orchard.local.toml`; `--mesa-tree` is the same)
builds the image's Mesa from a Mesa tree as it is, such as a checkout of
OrchardLinux/mesa, with the package repository's recipe: the build entry
gets `ORCHARD_PACKAGE_SOURCE=mesa=DIR` beside `ORCHARD_PACKAGES`, and the
packages checkout's `ci/build-package` builds it. Without a packages
checkout (`--packages`, `packages`, or one beside the distribution's or the
Mesa tree) the one orchard keeps in the cache is used (below).

## Mesa and kernel trees

Started in a Mesa tree (its `meson.build` is `project('mesa', …)`) or a
kernel tree (`Kconfig`, `Makefile` and `arch/arm64` or `arch/arm`), or a
directory inside one, with no `orchard.toml` on the way, `build` says
which tree it picked up and builds with it:

```sh
cd ~/src/mesa && orchard build      # = orchard build --mesa . for the default distribution
cd ~/src/linux && orchard build     # = the board's kernel from --kernel .
```

`--mesa`/`--kernel` or `orchard.local.toml` (in the tree) name another tree
first. The board or platform is chosen as everywhere: `--device`,
`--platform`, `orchard.local.toml`, else the attached device.

- **A Mesa tree** builds the default distribution, Omarchy A, with that
  Mesa: `distribution` in `orchard.local.toml`, else an `omarchy-a`
  checkout beside the tree, else a checkout of OrchardLinux/omarchy-a
  `main` that orchard keeps in its cache (`checkouts/omarchy-a`), moved to
  the newest `main` at each build and keeping only its newest release. The
  package repository the same way: `packages` in `orchard.local.toml`, one
  beside the tree or the distribution, else `checkouts/packages`. The
  result is that distribution's release, as in its checkout.
- **A kernel tree** builds the chosen board's kernel from it, as
  `--kernel DIR` builds it, and the platform layer installed systems take
  (what `orchard install NAME --kernel DIR` installs); the result is the
  layer, and `DIR/.orchard-out/PLATFORM/commands.sh` what ran.

Mesa's build stays in the tree too, in `DIR/.orchard-out/packages/mesa-ARCH/`
(which git ignores, by the `.gitignore` the build puts there): the build
directory, where ninja compiles only what changed, and the compiler cache
(at most 2 GiB). The first build compiles all of Mesa; after an edit only
what changed compiles. The packages checkout keeps the builder image
(`localhost/orchard-packages-builder:mesa-ARCH-…`, one per day and
architecture). Deleting `DIR/.orchard-out` frees the space; a build checks
the 10 GB of free space on the tree's disk too.

## Recipes

The recipes (`kernel/build`, `boot/m1n1/build`, the assembly scripts in
`producers/` …) come from `--data DIR`, an orchard checkout, else from
orchard's newest dev build: every build asks which one that is and fetches
its recipes when they are new (`recipes/TAG` in the cache). Its kernel, m1n1
and tools are looked for in that same dev build, so a build of its recipes
downloads them instead of compiling. Without a network the recipes fetched
last are used, with what the cache holds for them: a build that worked once
works again offline. They are Python scripts and need
Python 3.11 or newer: `ORCHARD_PYTHON`, else `python3`, else the newest
`python3.N` on PATH. Most build in Podman containers; a failed recipe says
when Podman is missing, does not answer, or its VM is not running.

`producers/contract.toml` in the data says which files decide each
component and which version the kernel producers have. Data without it, or
that states more than this orchard knows, is refused.

## Components and their keys

Each part is a directory `components/NAME/KEY` in the cache, never changed
after it is made. The key is the SHA-256 of what decides its content: the
recipe files, the source tree, the build settings. Every file of an entry is
recorded with its hash and checked before each use; identical files are
stored once.

- **A hit** reuses the entry. **A miss** says which inputs differ from the
  newest entry, and builds.
- **Dev build components**: orchard's CI publishes kernels, m1n1 and the
  static tools under the same keys. A build takes the dev build's m1n1 and
  tools when its own key matches, and the kernel too: a payload's unless
  a kernel tree is given (or, with data from before the kernel key covered
  them, its board has modules of its own), and every kernel bundle of `inputs`. `ORCHARD_PUBLISHED=off` builds
  everything here; `ORCHARD_KERNEL=local` only the kernels.
- `orchard component-keys --output FILE [PLATFORM…]` writes those keys
  as CI publishes them (`component-keys.json`), from the data's files
  alone, for comparing with what CI published. CI itself does not use
  orchard. It is not listed in `--help`.
- **Pongo** needs macOS with Xcode to build and is the same for every
  device: an unchanged recipe uses the released binary.

## The kernel

One per platform, in two layers: the base (the compiled kernel, every
board's device tree, the in-tree modules, and what external modules build
against) and a board's layer (its external modules).

- **Orchard's own source** is OrchardLinux/linux at the commit the
  platform's lock names, kept as an editable tree in the cache
  (`kernel-work/PLATFORM/source`) beside the compiler's output. Its
  identity is the Git tree its content would be committed as, so local
  edits are part of the key and build incrementally.
- **Another commit in the lock** moves that one tree in place: only the
  files that differ are written, so only those compile again. With local
  edits in the tree the move is refused, never discarded. Two checkouts
  whose locks name different commits share the tree and move it back and
  forth; `--kernel DIR` is for work that should keep its own.
- **`--kernel DIR`** builds a developer's tree as it is, inside itself
  (`DIR/.orchard-out/`), cached apart, as `--mesa DIR` builds Mesa. `orchard install NAME --kernel DIR`
  installs a published release with such a kernel
  ([install.md](install.md#a-kernel-of-your-own)).

## Space

A build refuses to start below 10 GB free (`ORCHARD_MIN_FREE_GB`). Before
it starts it deletes least recently used entries until the build cache and the
downloaded files together fit their limit of 20 GiB
(`ORCHARD_CACHE_BUDGET_GB`): older components, work directories and kernel
trees without local edits, never the newest of each, what interrupted builds
left, and downloads no running command uses ([cache.md](cache.md)).

## Several builds, and Ctrl-C

Builds share the cache; one process makes an entry while others wait for
it, and a kernel tree has its own lock. Ctrl-C ends the running recipe and
the build removes what it staged; a second one ends it at once. The exit
status is 130.

Producers print to stderr; stdout carries the result, or with `--explain`
the script. A failed recipe gives the error `build` (exit status 15).
Variables: [reference.md](reference.md#environment).
