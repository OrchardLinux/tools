//! Prepares the transaction-private P105 native recovery route.
//!
//! This is the composition boundary between the verified public recipe,
//! retained private Apple inputs, per-run SSH keys, the offline materializer,
//! and the immutable journal binding.

use super::journal::{
    ContentReceipt, MemberReceipt, NativeInputsBinding, NativeMaterializationBinding,
    NativePublicKeyBinding, NativeRouteBinding, ProviderBinding, TargetBinding,
};
use super::native_materialization::{self, Request, SourceReceipt, Target};
use super::native_materializer::{self, ResultReceipt};
use super::native_provider::{Member, Provider};
use super::{native_sources, transaction_keys};
use orchard_boards::release::Receipt;
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const KEYS: &str = "keys";
const NATIVE: &str = "native";
const REQUEST: &str = "materialize-request.json";
const OUTPUT: &str = "materialized";
const MANIFEST: &str = "MANIFEST.json";
const MAX_REQUEST: u64 = 128 << 10;
const MAX_MANIFEST: u64 = 1 << 20;

/// A fully authenticated native route plus the private paths needed by the
/// later native and Linux recovery transports.
pub struct Prepared {
    pub binding: NativeRouteBinding,
    pub keys: transaction_keys::TransactionKeys,
    pub materialization: ResultReceipt,
}

/// Creates or resumes the fixed native recovery state for one resize run.
///
/// `run_directory` is the existing owner-only transaction directory. The
/// source store contains the seven qualified Apple-derived inputs. Every
/// retained object is reauthenticated before the existing request and output
/// are accepted.
pub fn prepare(
    provider: &Provider,
    sources: &native_sources::Store,
    run_directory: &Path,
    run_id: &str,
    target: &TargetBinding,
) -> Result<Prepared> {
    prepare_with(
        provider,
        run_directory,
        run_id,
        target,
        || sources.resolve(),
        native_materialization::request,
        native_materializer::materialize,
    )
}

fn prepare_with<Resolve, Build, Materialize>(
    provider: &Provider,
    run_directory: &Path,
    run_id: &str,
    target: &TargetBinding,
    mut resolve: Resolve,
    build: Build,
    materialize: Materialize,
) -> Result<Prepared>
where
    Resolve: FnMut() -> Result<BTreeMap<String, SourceReceipt>>,
    Build: FnOnce(
        &Provider,
        &str,
        Target,
        BTreeMap<String, SourceReceipt>,
        native_materialization::TransactionKeys,
    ) -> Result<Request>,
    Materialize: FnOnce(&Provider, &Request, &Path) -> Result<ResultReceipt>,
{
    if !run_directory.is_absolute() {
        return Err(format_error("the native route directory is not absolute"));
    }
    // Reject an altered provider before private source or key state is
    // admitted. The same gate runs again while the journal binding is made.
    provider_binding(provider)?;
    let materialization_target = materialization_target(target)?;
    // Resolve before creating per-run state. Missing or altered private input
    // therefore leaves no key authority which could be mistaken for a usable
    // transaction.
    let sources = resolve()?;
    let keys = transaction_keys::load_or_create(&run_directory.join(KEYS), run_id)?;
    let request_keys = native_materialization::transaction_keys(
        run_id,
        &keys.client_public.path,
        &keys.native_host_private,
        &keys.native_host_public.path,
    )?;
    let request = build(
        provider,
        run_id,
        materialization_target,
        sources,
        request_keys,
    )?;
    let materialization = materialize(provider, &request, run_directory)?;
    if resolve()? != request.sources {
        return Err(changed(
            "native source evidence changed during materialization",
        ));
    }
    let current_keys = transaction_keys::load_or_create(&run_directory.join(KEYS), run_id)?;
    if current_keys != keys {
        return Err(changed(
            "native transaction keys changed during materialization",
        ));
    }
    let binding = route_binding(
        provider,
        run_directory,
        run_id,
        target,
        &keys,
        &request,
        &materialization,
    )?;
    Ok(Prepared {
        binding,
        keys,
        materialization,
    })
}

fn route_binding(
    provider: &Provider,
    run_directory: &Path,
    run_id: &str,
    target: &TargetBinding,
    keys: &transaction_keys::TransactionKeys,
    request: &Request,
    result: &ResultReceipt,
) -> Result<NativeRouteBinding> {
    let expected_target = materialization_target(target)?;
    if provider.route != "p105-resize-native"
        || request.run_id != run_id
        || request.target != expected_target
        || keys.run_id != run_id
    {
        return Err(changed("native route identity changed during preparation"));
    }
    let expected_native = run_directory.join(NATIVE);
    let expected_request = expected_native.join(REQUEST);
    let expected_output = expected_native.join(OUTPUT);
    if result.request_path != expected_request
        || result.output_path != expected_output
        || result.materialization.root != expected_output
    {
        return Err(changed(
            "native materialization used another transaction path",
        ));
    }
    if result.materialization.provider_index != provider.index
        || result.materialization.provider_archive != provider.archive
        || result.materialization.request_sha256 != request.sha256
        || result.materialization.client_public_sha256 != keys.client_public.line_sha256
        || result.materialization.client_blob_sha256 != keys.client_public.blob_sha256
        || result.materialization.host_public_sha256 != keys.native_host_public.line_sha256
        || result.materialization.host_public_blob_sha256 != keys.native_host_public.blob_sha256
        || request.keys.client_public_path != keys.client_public.path
        || request.keys.client_public_line != keys.client_public.line
        || request.keys.client_public_sha256 != keys.client_public.line_sha256
        || request.keys.client_blob_sha256 != keys.client_public.blob_sha256
        || request.keys.host_private_path != keys.native_host_private
        || request.keys.host_public_path != keys.native_host_public.path
        || request.keys.host_public_line != keys.native_host_public.line
        || request.keys.host_public_sha256 != keys.native_host_public.line_sha256
        || request.keys.host_public_blob_sha256 != keys.native_host_public.blob_sha256
    {
        return Err(changed(
            "native provider, request, or transaction key evidence changed",
        ));
    }

    let request_receipt = exact_file(
        &result.request_path,
        "native/materialize-request.json",
        0o600,
        MAX_REQUEST,
        Some(&request.bytes),
        Some(&request.sha256),
        "native materialization request",
    )?;
    let manifest_receipt = exact_file(
        &result.output_path.join(MANIFEST),
        "native/materialized/MANIFEST.json",
        0o600,
        MAX_MANIFEST,
        None,
        Some(&result.materialization.manifest_sha256),
        "native materialization manifest",
    )?;
    let host_key = member_binding(
        &result.materialization.host_key,
        "etc/ssh/ssh_host_ed25519_key.pub",
        0o644,
        "native host public key",
    )?;
    if host_key.bytes != keys.native_host_public.line.len() as u64
        || host_key.sha256 != keys.native_host_public.line_sha256
    {
        return Err(changed("materialized native host key changed"));
    }

    let materialization = &result.materialization;
    require_sha(&materialization.boot_payload_sha256, "native boot payload")?;
    let mut provider_receipt = provider_binding(provider)?;
    provider_receipt.index =
        content_binding(&materialization.provider_index, "native provider index")?;
    provider_receipt.archive =
        content_binding(&materialization.provider_archive, "native provider archive")?;
    let ibec_raw = member_binding(
        &materialization.inputs.ibec_raw,
        "inputs/iBEC.raw",
        0o644,
        "native raw iBEC",
    )?;
    if ibec_raw.bytes != 282_624
        || ibec_raw.sha256 != "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
    {
        return Err(format_error("the native raw iBEC receipt is unqualified"));
    }
    Ok(NativeRouteBinding {
        name: provider.route.clone(),
        launch_contract_sha256: provider.launch.sha256().into(),
        provider: provider_receipt,
        materialization: NativeMaterializationBinding {
            request: request_receipt,
            manifest: manifest_receipt,
            client_public: public_key_binding(
                &keys.client_public,
                108,
                &format!("orchard-p105-client-{}", run_suffix(run_id)?),
                "native client public key",
            )?,
            host_public: public_key_binding(
                &keys.native_host_public,
                106,
                &format!("orchard-p105-host-{}", run_suffix(run_id)?),
                "native host public key",
            )?,
        },
        launcher: provider_member_binding(
            provider,
            &provider.launcher,
            "bin/launch-native",
            0o755,
            "native launcher",
        )?,
        host_key,
        inputs: NativeInputsBinding {
            ios_kloader: member_binding(
                &materialization.inputs.ios_kloader,
                "inputs/kloader",
                0o755,
                "native iOS kloader",
            )?,
            ibss_raw: member_binding(
                &materialization.inputs.ibss_raw,
                "inputs/iBSS.raw",
                0o644,
                "native raw iBSS",
            )?,
            ibec_raw,
            ramdisk: member_binding(
                &materialization.inputs.ramdisk,
                "inputs/ramdisk.dmg",
                0o600,
                "native private ramdisk",
            )?,
            devicetree_img3: member_binding(
                &materialization.inputs.devicetree_img3,
                "inputs/devicetree.img3",
                0o644,
                "native device tree IMG3",
            )?,
            kernelcache_img3: member_binding(
                &materialization.inputs.kernelcache_img3,
                "inputs/kernelcache.img3",
                0o644,
                "native kernelcache IMG3",
            )?,
            recovery_marker: member_binding(
                &materialization.inputs.recovery_marker,
                "inputs/recovery-marker",
                0o644,
                "native recovery marker",
            )?,
        },
        boot_payload_sha256: materialization.boot_payload_sha256.clone(),
    })
}

fn materialization_target(target: &TargetBinding) -> Result<Target> {
    let hex = target
        .ecid
        .strip_prefix("0x")
        .ok_or_else(|| format_error("the native target ECID is not canonical hexadecimal"))?;
    if !(8..=16).contains(&hex.len())
        || hex
            .bytes()
            .any(|byte| !byte.is_ascii_digit() && !(b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(
            "the native target ECID is not canonical hexadecimal",
        ));
    }
    let ecid = u64::from_str_radix(hex, 16)
        .map_err(|_| format_error("the native target ECID is not canonical hexadecimal"))?;
    if ecid == 0 || format!("0x{ecid:x}") != target.ecid {
        return Err(format_error(
            "the native target ECID is not canonical hexadecimal",
        ));
    }
    let target = Target {
        board: target.board.clone(),
        hardware_model: target.hardware_model.clone(),
        product: target.product.clone(),
        ios_build: target.ios_build.clone(),
        capacity_bytes: target.capacity_bytes,
        ecid,
    };
    if target.board != "p105"
        || target.hardware_model != "p105ap"
        || target.product != "iPad2,5"
        || target.ios_build != "13G36"
        || target.capacity_bytes != 64_000_000_000
    {
        return Err(format_error(
            "the native target is not the qualified P105 configuration",
        ));
    }
    Ok(target)
}

fn content_binding(receipt: &Receipt, name: &str) -> Result<ContentReceipt> {
    if receipt.url.is_empty() || receipt.bytes == 0 {
        return Err(format_error(format!("the {name} receipt is incomplete")));
    }
    require_sha(&receipt.sha256, name)?;
    Ok(ContentReceipt {
        url: receipt.url.clone(),
        bytes: receipt.bytes,
        sha256: receipt.sha256.clone(),
    })
}

fn provider_binding(provider: &Provider) -> Result<ProviderBinding> {
    if !provider.root.is_absolute()
        || provider.route != "p105-resize-native"
        || provider.platform != "darwin-arm64"
        || provider.source_repository.is_empty()
        || provider.source_repository.len() > 256
    {
        return Err(format_error("the native provider identity is invalid"));
    }
    require_revision(&provider.source_revision, "native provider revision")?;
    let binding = ProviderBinding {
        repository: provider.source_repository.clone(),
        revision: provider.source_revision.clone(),
        index: content_binding(&provider.index, "native provider index")?,
        archive: content_binding(&provider.archive, "native provider archive")?,
        manifest_sha256: checked_sha(&provider.manifest_sha256, "native provider manifest")?,
        materializer: provider_member_binding(
            provider,
            &provider.materializer,
            "bin/materialize-native",
            0o755,
            "native provider materializer",
        )?,
        recipe: provider_member_binding(
            provider,
            &provider.recipe,
            "recipe/p105-13G36.json",
            0o644,
            "native provider recipe",
        )?,
    };
    provider_member_binding(
        provider,
        &provider.launcher,
        "bin/launch-native",
        0o755,
        "native launcher",
    )?;
    Ok(binding)
}

fn member_binding(member: &Member, path: &str, mode: u32, name: &str) -> Result<MemberReceipt> {
    if member.path != path || member.bytes == 0 || member.mode != mode {
        return Err(format_error(format!("the {name} receipt is invalid")));
    }
    require_sha(&member.sha256, name)?;
    Ok(MemberReceipt {
        path: member.path.clone(),
        bytes: member.bytes,
        mode: member.mode,
        sha256: member.sha256.clone(),
    })
}

fn provider_member_binding(
    provider: &Provider,
    member: &Member,
    path: &str,
    mode: u32,
    name: &str,
) -> Result<MemberReceipt> {
    let expected = member_binding(member, path, mode, name)?;
    let current = exact_file(
        &provider.path(member),
        path,
        mode,
        member.bytes,
        None,
        Some(&member.sha256),
        name,
    )?;
    if current != expected {
        return Err(changed(format!("the retained {name} changed")));
    }
    Ok(expected)
}

fn public_key_binding(
    key: &transaction_keys::PublicKey,
    bytes: u64,
    comment: &str,
    name: &str,
) -> Result<NativePublicKeyBinding> {
    if key.line.len() as u64 != bytes || key.comment != comment {
        return Err(changed(format!("the {name} contract changed")));
    }
    require_sha(&key.line_sha256, name)?;
    require_sha(&key.blob_sha256, &format!("{name} blob"))?;
    Ok(NativePublicKeyBinding {
        algorithm: "ssh-ed25519".into(),
        bytes,
        sha256: key.line_sha256.clone(),
        blob_sha256: key.blob_sha256.clone(),
        comment: key.comment.clone(),
    })
}

fn exact_file(
    path: &Path,
    recorded_path: &str,
    mode: u32,
    maximum: u64,
    expected_bytes: Option<&[u8]>,
    expected_sha256: Option<&str>,
    name: &str,
) -> Result<MemberReceipt> {
    exact_file_with(
        path,
        FileExpectation {
            recorded_path,
            mode,
            maximum,
            expected_bytes,
            expected_sha256,
            name,
        },
        || {},
    )
}

struct FileExpectation<'a> {
    recorded_path: &'a str,
    mode: u32,
    maximum: u64,
    expected_bytes: Option<&'a [u8]>,
    expected_sha256: Option<&'a str>,
    name: &'a str,
}

fn exact_file_with(
    path: &Path,
    expected: FileExpectation<'_>,
    after_open: impl FnOnce(),
) -> Result<MemberReceipt> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let opened = file.metadata().context(path.display())?;
    let named = fs::symlink_metadata(path).context(path.display())?;
    if !safe_file(&opened, expected.mode, expected.maximum) || !same_file(&opened, &named) {
        return Err(changed(format!(
            "the retained {} has unsafe metadata",
            expected.name
        )));
    }
    after_open();
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    let read_limit = expected
        .maximum
        .checked_add(1)
        .ok_or_else(|| format_error("the retained file limit overflows"))?;
    (&mut file)
        .take(read_limit)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    let opened_after = file.metadata().context(path.display())?;
    let named_after = fs::symlink_metadata(path).context(path.display())?;
    if bytes.len() as u64 != opened.len()
        || !same_metadata(&opened, &opened_after)
        || !same_file(&opened_after, &named_after)
        || !safe_file(&named_after, expected.mode, expected.maximum)
    {
        return Err(changed(format!(
            "the retained {} changed while it was read",
            expected.name
        )));
    }
    let digest = sha256(&bytes);
    if expected.expected_bytes.is_some_and(|value| value != bytes)
        || expected
            .expected_sha256
            .is_some_and(|value| value != digest)
    {
        return Err(changed(format!("the retained {} changed", expected.name)));
    }
    Ok(MemberReceipt {
        path: expected.recorded_path.into(),
        bytes: opened.len(),
        mode: expected.mode,
        sha256: digest,
    })
}

fn safe_file(metadata: &fs::Metadata, mode: u32, maximum: u64) -> bool {
    metadata.file_type().is_file()
        && metadata.uid() == effective_uid()
        && metadata.nlink() == 1
        && metadata.mode() & 0o7777 == mode
        && metadata.len() > 0
        && metadata.len() <= maximum
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn same_metadata(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    same_file(left, right)
        && left.uid() == right.uid()
        && left.nlink() == right.nlink()
        && left.mode() == right.mode()
        && left.len() == right.len()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
}

fn run_suffix(run_id: &str) -> Result<String> {
    if run_id.len() != 36
        || run_id.as_bytes().get(8) != Some(&b'-')
        || run_id.as_bytes().get(13) != Some(&b'-')
        || run_id.as_bytes().get(18) != Some(&b'-')
        || run_id.as_bytes().get(23) != Some(&b'-')
        || run_id.bytes().enumerate().any(|(index, byte)| {
            !matches!(index, 8 | 13 | 18 | 23)
                && (!byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        })
    {
        return Err(format_error("the native route run ID is not canonical"));
    }
    Ok(run_id
        .bytes()
        .filter(|byte| *byte != b'-')
        .take(6)
        .map(char::from)
        .collect())
}

fn checked_sha(value: &str, name: &str) -> Result<String> {
    require_sha(value, name)?;
    Ok(value.into())
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64
        || value
            .bytes()
            .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
    {
        return Err(format_error(format!("the {name} digest is invalid")));
    }
    Ok(())
}

fn require_revision(value: &str, name: &str) -> Result<()> {
    if value.len() != 40
        || value
            .bytes()
            .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
    {
        return Err(format_error(format!("the {name} is invalid")));
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message)
}

#[cfg(test)]
mod tests {
    use super::super::native_materialization::{Inputs, Materialization, TransactionKeys};
    use super::*;
    use crate::external_resize::journal::{
        linux_boot_payload_sha256, native_route_boot_payload_sha256, LinuxRouteBinding,
        ReleaseBinding, RouteBinding, RunBinding, Store,
    };
    use orchard_boards::release::Receipt;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const RUN: &str = "01234567-89ab-cdef-8123-456789abcdef";
    const IBEC: &str = "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9";
    const MANIFEST_BYTES: &[u8] = b"authenticated materialization manifest\n";

    struct Fixture {
        _temporary: tempfile::TempDir,
        run: PathBuf,
        provider: Provider,
        target: TargetBinding,
    }

    fn private_directory(path: &Path) {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let run = temporary.path().join("run");
        private_directory(&run);
        Fixture {
            provider: provider(temporary.path().join("provider")),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0xaaaabbbbccc".into(),
                capacity_bytes: 64_000_000_000,
            },
            _temporary: temporary,
            run,
        }
    }

    fn receipt(url: &str, bytes: u64, digest: char) -> Receipt {
        Receipt {
            url: url.into(),
            bytes,
            sha256: digest.to_string().repeat(64),
            expanded_bytes: None,
        }
    }

    fn member(path: &str, bytes: u64, mode: u32, digest: &str) -> Member {
        Member {
            path: path.into(),
            bytes,
            mode,
            sha256: digest.into(),
        }
    }

    fn provider(root: PathBuf) -> Provider {
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("recipe")).unwrap();
        let materializer = b"materializer\n";
        let launcher = b"launcher\n";
        let recipe = b"recipe\n";
        write_mode(&root.join("bin/materialize-native"), materializer, 0o755);
        write_mode(&root.join("bin/launch-native"), launcher, 0o755);
        write_mode(&root.join("recipe/p105-13G36.json"), recipe, 0o644);
        Provider {
            root,
            route: "p105-resize-native".into(),
            platform: "darwin-arm64".into(),
            index: receipt("file:///native-index.json", 100, 'a'),
            archive: receipt("file:///native-provider.tar.gz", 200, 'b'),
            manifest_sha256: "c".repeat(64),
            source_repository: "example/native-provider".into(),
            source_revision: "d".repeat(40),
            materializer: member(
                "bin/materialize-native",
                materializer.len() as u64,
                0o755,
                &sha256(materializer),
            ),
            launcher: member(
                "bin/launch-native",
                launcher.len() as u64,
                0o755,
                &sha256(launcher),
            ),
            launch: super::super::native_provider::test_launch_contract(),
            recipe: member(
                "recipe/p105-13G36.json",
                recipe.len() as u64,
                0o644,
                &sha256(recipe),
            ),
        }
    }

    fn fake_request(
        provider: &Provider,
        run_id: &str,
        target: Target,
        sources: BTreeMap<String, SourceReceipt>,
        keys: TransactionKeys,
    ) -> Result<Request> {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "provider": {
                "repository": provider.source_repository,
                "revision": provider.source_revision,
                "index": provider.index.sha256,
                "archive": provider.archive.sha256,
                "manifest": provider.manifest_sha256,
                "recipe": provider.recipe.sha256,
            },
            "run_id": run_id,
            "target": target,
            "client": keys.client_public_sha256,
            "host": keys.host_public_sha256,
            "sources": sources.keys().collect::<Vec<_>>(),
        }))
        .unwrap();
        Ok(Request {
            sha256: sha256(&bytes),
            bytes,
            run_id: run_id.into(),
            target,
            sources,
            keys,
        })
    }

    fn output_member(path: &str, bytes: u64, mode: u32, digest: &str) -> Member {
        member(path, bytes, mode, digest)
    }

    fn journal_content(name: &str, digest: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.invalid/{name}"),
            bytes: 4096,
            sha256: digest.into(),
        }
    }

    fn journal_member(path: &str, mode: u32, digest: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1024,
            mode,
            sha256: digest.into(),
        }
    }

    fn run_binding(fixture: &Fixture, native: NativeRouteBinding) -> RunBinding {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let c = "c".repeat(64);
        let d = "d".repeat(64);
        let authorized_key_blob_sha256 = native.materialization.client_public.blob_sha256.clone();
        let mut binding = RunBinding {
            run_id: RUN.into(),
            target: fixture.target.clone(),
            board_data: crate::external_resize::journal::test_board_data_binding(),
            release: ReleaseBinding {
                index_sha256: a.clone(),
                archive_sha256: b.clone(),
                manifest_sha256: c.clone(),
                source_revision: "a".repeat(40),
                driver_revision: "b".repeat(40),
                orchard_recovery_revision: "c".repeat(40),
                storage_fence_sha256: d.clone(),
            },
            routes: RouteBinding {
                native,
                linux: LinuxRouteBinding {
                    name: "p105-resize-linux".into(),
                    orchard_repository: "OrchardLinux/orchard".into(),
                    orchard_revision: "c".repeat(40),
                    index: journal_content("index.toml", &a),
                    release: journal_content("release.toml", &b),
                    platform_layer: journal_content("platform.tar.gz", &c),
                    install_tools: journal_content("install-tools.tar.gz", &d),
                    m1n1: journal_content("m1n1-armv7.macho", &a),
                    m1n1_revision: "e".repeat(40),
                    m1n1_source_key: b.clone(),
                    devicetree: journal_member("boot/p105.dtb", 0o644, &c),
                    storage_fence: journal_member("install/storage-fence", 0o755, &d),
                    authorized_keys: journal_member("install/authorized_keys", 0o600, &a),
                    authorized_key_blob_sha256,
                    boot_payload_sha256: String::new(),
                },
            },
        };
        binding.routes.linux.boot_payload_sha256 = linux_boot_payload_sha256(&binding).unwrap();
        binding
    }

    fn fake_materialize(
        provider: &Provider,
        request: &Request,
        run_directory: &Path,
    ) -> Result<ResultReceipt> {
        let native = run_directory.join(NATIVE);
        if !native.exists() {
            private_directory(&native);
        }
        let request_path = native.join(REQUEST);
        if !request_path.exists() {
            write_mode(&request_path, &request.bytes, 0o600);
        }
        let output_path = native.join(OUTPUT);
        if !output_path.exists() {
            private_directory(&output_path);
            write_mode(&output_path.join(MANIFEST), MANIFEST_BYTES, 0o600);
        }
        let host = &request.keys.host_public_line;
        let inputs = Inputs {
            ios_kloader: output_member("inputs/kloader", 1, 0o755, &"2".repeat(64)),
            ibss_raw: output_member("inputs/iBSS.raw", 2, 0o644, &"3".repeat(64)),
            ibec_raw: output_member("inputs/iBEC.raw", 282_624, 0o644, IBEC),
            ramdisk: output_member("inputs/ramdisk.dmg", 3, 0o600, &"4".repeat(64)),
            devicetree_img3: output_member("inputs/devicetree.img3", 4, 0o644, &"5".repeat(64)),
            kernelcache_img3: output_member("inputs/kernelcache.img3", 5, 0o644, &"6".repeat(64)),
            recovery_marker: output_member("inputs/recovery-marker", 6, 0o644, &"7".repeat(64)),
        };
        let boot_payload_sha256 =
            native_materialization::boot_payload_hash(provider, request, &inputs)?;
        Ok(ResultReceipt {
            request_path,
            output_path: output_path.clone(),
            materialization: Materialization {
                root: output_path,
                provider_index: provider.index.clone(),
                provider_archive: provider.archive.clone(),
                manifest_sha256: sha256(MANIFEST_BYTES),
                request_sha256: request.sha256.clone(),
                client_public_sha256: request.keys.client_public_sha256.clone(),
                client_blob_sha256: request.keys.client_blob_sha256.clone(),
                host_public_sha256: request.keys.host_public_sha256.clone(),
                host_public_blob_sha256: request.keys.host_public_blob_sha256.clone(),
                host_key: output_member(
                    "etc/ssh/ssh_host_ed25519_key.pub",
                    host.len() as u64,
                    0o644,
                    &request.keys.host_public_sha256,
                ),
                inputs,
                boot_payload_sha256,
            },
        })
    }

    fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn prepare_fake(fixture: &Fixture) -> Result<Prepared> {
        prepare_with(
            &fixture.provider,
            &fixture.run,
            RUN,
            &fixture.target,
            || Ok(BTreeMap::new()),
            fake_request,
            fake_materialize,
        )
    }

    #[test]
    fn fresh_preparation_builds_the_exact_journal_route() {
        let fixture = fixture();
        let prepared = prepare_fake(&fixture).unwrap();
        let binding = &prepared.binding;
        assert_eq!(binding.name, "p105-resize-native");
        assert_eq!(binding.provider.repository, "example/native-provider");
        assert_eq!(binding.provider.revision, "d".repeat(40));
        assert_eq!(binding.provider.index.sha256, "a".repeat(64));
        assert_eq!(binding.provider.archive.sha256, "b".repeat(64));
        assert_eq!(binding.provider.manifest_sha256, "c".repeat(64));
        assert_eq!(binding.materialization.request.mode, 0o600);
        assert_eq!(
            binding.materialization.request.sha256,
            prepared.materialization.materialization.request_sha256
        );
        assert_eq!(binding.materialization.manifest.mode, 0o600);
        assert_eq!(
            binding.materialization.client_public.blob_sha256,
            prepared.keys.client_public.blob_sha256
        );
        assert_eq!(
            binding.materialization.host_public.blob_sha256,
            prepared.keys.native_host_public.blob_sha256
        );
        assert_eq!(
            binding.host_key.sha256,
            prepared.keys.native_host_public.line_sha256
        );
        assert_eq!(binding.inputs.ibec_raw.bytes, 282_624);
        assert_eq!(binding.inputs.ibec_raw.sha256, IBEC);
        assert_eq!(binding.inputs.ramdisk.mode, 0o600);
        assert_eq!(
            binding.boot_payload_sha256,
            native_route_boot_payload_sha256(&fixture.target, binding).unwrap()
        );
        assert_eq!(
            binding.boot_payload_sha256,
            prepared.materialization.materialization.boot_payload_sha256
        );
        let run_binding = run_binding(&fixture, binding.clone());
        Store::create(
            &fixture.run.parent().unwrap().join("journal-admission"),
            run_binding,
        )
        .unwrap();
        let journal = serde_json::to_string(binding).unwrap();
        assert!(!journal.contains("native_host_ed25519"));
        assert!(!journal.contains("client_ed25519"));
    }

    #[test]
    fn resume_reuses_keys_request_output_and_binding() {
        let fixture = fixture();
        let invoked = Arc::new(AtomicUsize::new(0));
        let prepare_once = |invoked: Arc<AtomicUsize>| {
            prepare_with(
                &fixture.provider,
                &fixture.run,
                RUN,
                &fixture.target,
                || Ok(BTreeMap::new()),
                fake_request,
                move |provider, request, run| {
                    if !run.join(NATIVE).join(OUTPUT).exists() {
                        invoked.fetch_add(1, Ordering::SeqCst);
                    }
                    fake_materialize(provider, request, run)
                },
            )
        };
        let first = prepare_once(Arc::clone(&invoked)).unwrap();
        let key_before = fs::metadata(&first.keys.native_host_private).unwrap();
        let manifest_before =
            fs::metadata(first.materialization.output_path.join(MANIFEST)).unwrap();
        let second = prepare_once(Arc::clone(&invoked)).unwrap();
        let key_after = fs::metadata(&second.keys.native_host_private).unwrap();
        let manifest_after =
            fs::metadata(second.materialization.output_path.join(MANIFEST)).unwrap();
        assert_eq!(invoked.load(Ordering::SeqCst), 1);
        assert_eq!(first.binding, second.binding);
        assert_eq!(first.keys, second.keys);
        assert_eq!(first.materialization, second.materialization);
        assert_eq!(key_before.ino(), key_after.ino());
        assert_eq!(key_before.mtime(), key_after.mtime());
        assert_eq!(manifest_before.ino(), manifest_after.ino());
        assert_eq!(manifest_before.mtime(), manifest_after.mtime());
    }

    #[test]
    fn missing_source_fails_before_transaction_state_is_created() {
        let fixture = fixture();
        let source_root = fixture._temporary.path().join("sources");
        let store = native_sources::Store::open(&source_root).unwrap();
        let error = prepare(
            &fixture.provider,
            &store,
            &fixture.run,
            RUN,
            &fixture.target,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, Code::NotFound);
        assert!(!fixture.run.join(KEYS).exists());
        assert!(!fixture.run.join(NATIVE).exists());
    }

    #[test]
    fn target_and_provider_fail_before_transaction_state_is_created() {
        let fixture = fixture();
        let source_root = fixture._temporary.path().join("sources");
        let store = native_sources::Store::open(&source_root).unwrap();

        for ecid in ["0x1", "0x1234567890abcdef0"] {
            let mut target = fixture.target.clone();
            target.ecid = ecid.into();
            assert!(prepare(&fixture.provider, &store, &fixture.run, RUN, &target).is_err());
            assert!(!fixture.run.join(KEYS).exists());
            assert!(!fixture.run.join(NATIVE).exists());
        }

        write_mode(
            &fixture.provider.path(&fixture.provider.launcher),
            b"changed launcher\n",
            0o755,
        );
        let error = prepare(
            &fixture.provider,
            &store,
            &fixture.run,
            RUN,
            &fixture.target,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(!fixture.run.join(KEYS).exists());
        assert!(!fixture.run.join(NATIVE).exists());
    }

    #[test]
    fn source_key_and_materialization_tampering_are_refused() {
        let source_fixture = fixture();
        let source_root = source_fixture._temporary.path().join("sources");
        let store = native_sources::Store::open(&source_root).unwrap();
        write_mode(
            &store.root().join("objects/unexpected"),
            b"unexpected",
            0o600,
        );
        assert_eq!(store.resolve().unwrap_err().code, Code::Refused);

        let key_fixture = fixture();
        let first = prepare_fake(&key_fixture).unwrap();
        fs::set_permissions(
            &first.keys.native_host_public.path,
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(prepare_fake(&key_fixture).is_err());

        let output_fixture = fixture();
        let first = prepare_fake(&output_fixture).unwrap();
        write_mode(
            &first.materialization.output_path.join(MANIFEST),
            b"changed materialization manifest\n",
            0o600,
        );
        let error = prepare_fake(&output_fixture).err().unwrap();
        assert_eq!(error.code, Code::DeviceChanged);
    }

    #[test]
    fn provider_swap_fails_while_an_equivalent_cache_root_resumes() {
        let fixture = fixture();
        let first = prepare_fake(&fixture).unwrap();

        let relocated = provider(fixture._temporary.path().join("relocated-provider"));
        let equivalent = prepare_with(
            &relocated,
            &fixture.run,
            RUN,
            &fixture.target,
            || Ok(BTreeMap::new()),
            fake_request,
            fake_materialize,
        )
        .unwrap();
        assert_eq!(first.binding, equivalent.binding);

        let mut swapped = relocated;
        swapped.source_revision = "9".repeat(40);
        let error = prepare_with(
            &swapped,
            &fixture.run,
            RUN,
            &fixture.target,
            || Ok(BTreeMap::new()),
            fake_request,
            fake_materialize,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, Code::DeviceChanged);
    }

    #[test]
    fn retained_receipts_reject_growth_and_path_replacement() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("receipt");
        let original = b"original";
        let original_sha256 = sha256(original);
        write_mode(&path, original, 0o600);
        let old = temporary.path().join("old-receipt");
        let error = exact_file_with(
            &path,
            FileExpectation {
                recorded_path: "receipt",
                mode: 0o600,
                maximum: original.len() as u64,
                expected_bytes: Some(original),
                expected_sha256: Some(&original_sha256),
                name: "test receipt",
            },
            || {
                fs::rename(&path, &old).unwrap();
                write_mode(&path, original, 0o600);
            },
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);

        let growing = temporary.path().join("growing");
        write_mode(&growing, b"grow", 0o600);
        let error = exact_file_with(
            &growing,
            FileExpectation {
                recorded_path: "growing",
                mode: 0o600,
                maximum: 16,
                expected_bytes: None,
                expected_sha256: None,
                name: "growing receipt",
            },
            || {
                let mut file = OpenOptions::new().append(true).open(&growing).unwrap();
                file.write_all(b"ing").unwrap();
            },
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
    }
}
