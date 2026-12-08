use super::*;
use crate::external_resize::convert::{CollectedTicket, LinuxGeometry, VerifiedP105Ticket};
use crate::external_resize::journal::{
    linux_boot_payload_sha256, mutation_ledger_key, native_boot_payload_sha256, ApprovalBinding,
    ContentReceipt, DispatchBinding, DriverMutationEvidence, IdentityBinding,
    InstallPartitionBinding, InstallTableBinding, MemberReceipt, NativeInputsBinding,
    NativeMaterializationBinding, NativePublicKeyBinding, NativeRouteBinding, Operation,
    PlanBinding, ProviderBinding, ReleaseBinding, RouteBinding, RunBinding, Store, TicketBinding,
};
use crate::external_resize::qualification::{QualificationRun, State as QualificationState};
use crate::external_resize::run_discovery::{self, RunDisposition, RunPurpose};
use crate::install_guard::InstallGuard;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const E: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const ENTRY: &str = "omarchy-a-11111111-6.12.0-orchard";
const SECTOR_BYTES: u64 = 4096;
const MEDIA_BYTES: u64 = 64_000_000_000;
const CHUNK_BYTES: u64 = 64 << 20;
const LINUX_BEGIN: u64 = 45_665_857_536;
const LINUX_END: u64 = 63_417_901_056;
const PHYSICAL_BEGIN: u64 = 45_768_245_248;
const LINUX_BYTES_TOTAL: u64 = 17_752_043_520;
const BOOT_BYTES: u64 = 512 << 20;
const ROOT_BYTES: u64 = LINUX_BYTES_TOTAL - BOOT_BYTES;

fn content(name: &str, sha256: &str) -> ContentReceipt {
    ContentReceipt {
        url: format!("https://example.invalid/{name}"),
        bytes: 4096,
        sha256: sha256.into(),
    }
}

fn member(path: &str, sha256: &str) -> MemberReceipt {
    MemberReceipt {
        path: path.into(),
        bytes: 1024,
        mode: if path.contains("launch")
            || path.ends_with("storage-fence")
            || path.ends_with("kloader")
        {
            0o755
        } else {
            0o644
        },
        sha256: sha256.into(),
    }
}

fn routes() -> RouteBinding {
    RouteBinding {
        native: NativeRouteBinding {
            name: "p105-resize-native".into(),
            launch_contract_sha256: E.into(),
            provider: ProviderBinding {
                repository: "example/native-provider".into(),
                revision: "d".repeat(40),
                index: content("native-index.json", A),
                archive: content("native-provider.tar.gz", B),
                manifest_sha256: C.into(),
                materializer: MemberReceipt {
                    mode: 0o755,
                    ..member("bin/materialize-native", A)
                },
                recipe: member("recipe/p105-13G36.json", B),
            },
            materialization: NativeMaterializationBinding {
                request: MemberReceipt {
                    mode: 0o600,
                    ..member("native/materialize-request.json", A)
                },
                manifest: MemberReceipt {
                    mode: 0o600,
                    ..member("native/materialized/MANIFEST.json", B)
                },
                client_public: NativePublicKeyBinding {
                    algorithm: "ssh-ed25519".into(),
                    bytes: 108,
                    sha256: A.into(),
                    blob_sha256: E.into(),
                    comment: "orchard-p105-client-123456".into(),
                },
                host_public: NativePublicKeyBinding {
                    algorithm: "ssh-ed25519".into(),
                    bytes: 106,
                    sha256: B.into(),
                    blob_sha256: C.into(),
                    comment: "orchard-p105-host-123456".into(),
                },
            },
            launcher: member("bin/launch-native", A),
            host_key: MemberReceipt {
                bytes: 106,
                ..member("etc/ssh/ssh_host_ed25519_key.pub", B)
            },
            inputs: NativeInputsBinding {
                ios_kloader: member("inputs/kloader", A),
                ibss_raw: member("inputs/iBSS.raw", B),
                ibec_raw: MemberReceipt {
                    bytes: 282_624,
                    sha256: "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
                        .into(),
                    ..member("inputs/iBEC.raw", C)
                },
                ramdisk: MemberReceipt {
                    mode: 0o600,
                    ..member("inputs/ramdisk.dmg", D)
                },
                devicetree_img3: member("inputs/devicetree.img3", A),
                kernelcache_img3: member("inputs/kernelcache.img3", B),
                recovery_marker: member("inputs/recovery-marker", C),
            },
            boot_payload_sha256: D.into(),
        },
        linux: LinuxRouteBinding {
            name: "p105-resize-linux".into(),
            orchard_repository: "OrchardLinux/orchard".into(),
            orchard_revision: "c".repeat(40),
            index: content("orchard-index.toml", A),
            release: content("orchard-release.toml", B),
            platform_layer: content("platform-armv7.tar.gz", C),
            install_tools: content("install-tools.tar.gz", D),
            m1n1: content("m1n1-armv7.macho", A),
            m1n1_revision: "e".repeat(40),
            m1n1_source_key: E.into(),
            devicetree: member("boot/p105.dtb", B),
            storage_fence: member("install/storage-fence", A),
            authorized_keys: MemberReceipt {
                path: "install/authorized_keys".into(),
                bytes: 81,
                mode: 0o600,
                sha256: C.into(),
            },
            authorized_key_blob_sha256: E.into(),
            boot_payload_sha256: D.into(),
        },
    }
}

fn binding(run_id: &str) -> RunBinding {
    let mut binding = RunBinding {
        run_id: run_id.into(),
        target: TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0x1f5e41c7da8".into(),
            capacity_bytes: MEDIA_BYTES,
        },
        board_data: crate::external_resize::journal::test_board_data_binding(),
        release: ReleaseBinding {
            index_sha256: A.into(),
            archive_sha256: B.into(),
            manifest_sha256: C.into(),
            source_revision: "a".repeat(40),
            driver_revision: "b".repeat(40),
            orchard_recovery_revision: "c".repeat(40),
            storage_fence_sha256: A.into(),
        },
        routes: routes(),
    };
    let suffix = &run_id[..6];
    binding.routes.native.materialization.client_public.comment =
        format!("orchard-p105-client-{suffix}");
    binding.routes.native.materialization.host_public.comment =
        format!("orchard-p105-host-{suffix}");
    binding.routes.native.boot_payload_sha256 = native_boot_payload_sha256(&binding).unwrap();
    binding.routes.linux.boot_payload_sha256 = linux_boot_payload_sha256(&binding).unwrap();
    binding
}

fn plan() -> PlanBinding {
    PlanBinding {
        plan_id: B.into(),
        receipt_sha256: C.into(),
    }
}

fn ticket() -> TicketBinding {
    TicketBinding {
        ticket_sha256: A.into(),
        layout_sha256: B.into(),
        resize_plan_id: B.into(),
        recovery_plan_id: E.into(),
        before_header_sha256: C.into(),
        allocated_header_sha256: D.into(),
        volume_identity_sha256: E.into(),
        layout_class: "p105-allocated".into(),
        space: "linux".into(),
        created_linux: true,
        replace_following: false,
        linux_number: 3,
        linux_partuuid: "11111111-1111-4111-8111-111111111111".into(),
        linux_virtual_begin: LINUX_BEGIN,
        linux_virtual_end: LINUX_END,
        linux_physical_begin: PHYSICAL_BEGIN,
        chunk_bytes: CHUNK_BYTES,
        linux_bytes: LINUX_BYTES_TOTAL,
        mapped_chunks: 265,
    }
}

fn collected_ticket(path: &Path) -> CollectedTicket {
    let binding = ticket();
    CollectedTicket {
        verified: VerifiedP105Ticket {
            path: path.join("ResizeHFS-Recovery.json"),
            ticket_sha256: binding.ticket_sha256.clone(),
            material_sha256: binding.layout_sha256.clone(),
            recovery_plan_id: binding.recovery_plan_id.clone(),
            resize_plan_id: binding.resize_plan_id.clone(),
            before_header: [0; orchard_formats::lwvm::HEADER_BYTES],
            allocated_header: [0; orchard_formats::lwvm::HEADER_BYTES],
            volume_identity: [0; 12],
            linux: LinuxGeometry {
                number: binding.linux_number as usize,
                partuuid: binding.linux_partuuid.clone(),
                virtual_begin: binding.linux_virtual_begin,
                virtual_end: binding.linux_virtual_end,
                physical_begin: binding.linux_physical_begin,
                bytes: binding.linux_bytes,
                chunk_bytes: binding.chunk_bytes,
                mapped_chunks: binding.mapped_chunks,
            },
        },
        binding,
    }
}

fn install_layout() -> InstallLayoutBinding {
    let root_end = LINUX_BEGIN + ROOT_BYTES;
    let boot_physical = PHYSICAL_BEGIN + ROOT_BYTES.div_ceil(CHUNK_BYTES) * CHUNK_BYTES;
    InstallLayoutBinding {
        installed_evidence: "p105-autonomous-v1".into(),
        plan_sha256: A.into(),
        entry_id: "omarchy-a".into(),
        image_sha256: B.into(),
        layer_sha256: C.into(),
        hfs_plan_id: B.into(),
        recovery_plan_id: E.into(),
        ticket_sha256: A.into(),
        ticket_layout_sha256: B.into(),
        before_header_sha256: C.into(),
        allocated_header_sha256: D.into(),
        volume_identity_sha256: E.into(),
        root_split: true,
        table: InstallTableBinding {
            path: "/dev/applesftl0".into(),
            kind: "lwvm".into(),
            sector_bytes: SECTOR_BYTES,
            media_bytes: MEDIA_BYTES,
            chunk_bytes: CHUNK_BYTES,
            inspected_header_sha256: D.into(),
            planned_header_sha256: C.into(),
            inspected_entries: 3,
            planned_entries: 4,
        },
        root: InstallPartitionBinding {
            number: 3,
            name: "Linux".into(),
            kind: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
            partuuid: "11111111-1111-4111-8111-111111111111".into(),
            virtual_begin: LINUX_BEGIN,
            virtual_end: root_end,
            physical_begin: PHYSICAL_BEGIN,
            bytes: ROOT_BYTES,
            start_blocks: PHYSICAL_BEGIN / SECTOR_BYTES,
            blocks: ROOT_BYTES / SECTOR_BYTES,
            attributes: 0,
            create: false,
            filesystem: "ext4".into(),
            filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
            label: "omarchy-a".into(),
        },
        boot: InstallPartitionBinding {
            number: 4,
            name: "Boot".into(),
            kind: "bc13c2ff-59e6-4262-a352-b275fd6f7172".into(),
            partuuid: "33333333-3333-4333-8333-333333333333".into(),
            virtual_begin: root_end,
            virtual_end: LINUX_END,
            physical_begin: boot_physical,
            bytes: BOOT_BYTES,
            start_blocks: boot_physical / SECTOR_BYTES,
            blocks: BOOT_BYTES / SECTOR_BYTES,
            attributes: 0,
            create: true,
            filesystem: "vfat".into(),
            filesystem_uuid: "A1B2C3D4".into(),
            label: String::new(),
        },
    }
}

fn identity(operation: Operation) -> IdentityBinding {
    IdentityBinding {
        boot_sha256: matches!(
            operation,
            Operation::NativeProve
                | Operation::LinuxPreflight
                | Operation::LinuxApply
                | Operation::OrchardInstall
        )
        .then(|| A.into()),
        session_sha256: B.into(),
    }
}

fn mutation(operation: Operation) -> bool {
    matches!(operation, Operation::IosShrink | Operation::LinuxApply)
}

fn mutation_plan(operation: Operation) -> &'static str {
    match operation {
        Operation::IosShrink => B,
        Operation::LinuxApply => E,
        _ => panic!("test operation has no mutation plan"),
    }
}

fn dispatch(run: &RunBinding, operation: Operation) -> DispatchBinding {
    DispatchBinding {
        request_sha256: A.into(),
        intent_sha256: mutation(operation).then(|| C.into()),
        ledger_key: mutation(operation)
            .then(|| mutation_ledger_key(run, operation, mutation_plan(operation)).unwrap()),
        identity: identity(operation),
    }
}

fn terminal(run: &RunBinding, operation: Operation) -> TerminalBinding {
    TerminalBinding {
        installed_entry: (operation == Operation::OrchardInstall).then(|| ENTRY.into()),
        receipt_sha256: C.into(),
        outcome: TerminalOutcome::Ok,
        identity: identity(operation),
        mutation: mutation(operation).then(|| DriverMutationEvidence {
            mutation_count: 1,
            ledger_key: mutation_ledger_key(run, operation, mutation_plan(operation)).unwrap(),
            intent_receipt_sha256: Some(B.into()),
            terminal_receipt_sha256: Some(C.into()),
        }),
    }
}

fn complete_store(directory: &Path, run_id: &str) -> Store {
    let run = binding(run_id);
    let mut store = Store::create(directory, run.clone()).unwrap();
    for operation in journal::OPERATIONS {
        if mutation(operation) {
            store
                .approve(
                    operation,
                    ApprovalBinding {
                        request_sha256: A.into(),
                        receipt_sha256: B.into(),
                    },
                )
                .unwrap();
        }
        if operation == Operation::OrchardInstall {
            store.bind_install_layout(install_layout()).unwrap();
        }
        store.begin(operation, dispatch(&run, operation)).unwrap();
        if operation == Operation::IosPlan {
            store.bind_plan(plan()).unwrap();
        }
        if operation == Operation::IosCollectTicket {
            store.bind_ticket(ticket()).unwrap();
        }
        store.finish(operation, terminal(&run, operation)).unwrap();
    }
    store
}

fn chosen() -> BTreeMap<String, String> {
    BTreeMap::from([
        (BLS_ENTRY.into(), ENTRY.into()),
        (MAP_RUNS.into(), "42".into()),
        (LINUX_BYTES.into(), "8388608".into()),
        (INITRD_BYTES.into(), "16777216".into()),
        (DEVICETREE_BYTES.into(), "65536".into()),
        (BLS_ENTRY_PATH.into(), format!("/loader/entries/{ENTRY}.conf")),
        (
            KERNEL_COMMAND_LINE.into(),
            "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into(),
        ),
    ])
}

fn launch() -> LaunchReceipt {
    LaunchReceipt {
        board: "p105".into(),
        unit: "001122aabbcc".into(),
        installed_location: "0x2110000".into(),
        installed_product: Some("Orchard Linux".into()),
        ready_path: "/run/omarchy-session/ready.json".into(),
        boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
        kernel_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
        ready_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
        ready_sha256: "af1cb028ededf9b44f53504733ed65055b0c4d6de29bf09e2b3f99c08073d840".into(),
        ready_size: 110,
        ready_raw_base64: "eyJib290X2lkIjoiMTIzNDU2NzgtMTIzNC00YWJjLThkZWYtMTIzNDU2Nzg5YWJjIiwic2hlbGxfcGlkIjozMjEsIndheWxhbmRfc29ja2V0IjoiL3J1bi91c2VyLzEwMDAvd2F5bGFuZC0xIn0=".into(),
        shell_pid: 321,
        shell_uid: 1000,
        wayland_socket: "/run/user/1000/wayland-1".into(),
        wayland_socket_uid: 1000,
        bls_entry: ENTRY.into(),
        sftl_map_runs: 42,
        linux_bytes: 8_388_608,
        initrd_bytes: 16_777_216,
        devicetree_bytes: 65_536,
        bls_entry_path: format!("/loader/entries/{ENTRY}.conf"),
        kernel_command_line: "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into(),
        chosen: chosen(),
        root_device: "/dev/applesftl0p3".into(),
        root_filesystem: "ext4".into(),
        root_filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
        boot_device: "/dev/applesftl0p4".into(),
        boot_filesystem: "vfat".into(),
        boot_partuuid: "33333333-3333-4333-8333-333333333333".into(),
        loader_release: "nightly-1".into(),
        m1n1_revision: "e".repeat(40),
        m1n1_source_key: E.into(),
        m1n1_artifact_sha256: A.into(),
        autoboot_macho_sha256: B.into(),
        final_img3_sha256: D.into(),
        proxy_opened: false,
    }
}

#[test]
fn persists_private_complete_autonomous_evidence_and_reopens_it() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");
    let first = persist(&directory, store.journal(), &launch()).unwrap();
    let second = persist(&directory, store.journal(), &launch()).unwrap();
    let reopened = open(&directory, store.journal()).unwrap();

    assert_eq!(first, second);
    assert_eq!(first, reopened);
    assert_eq!(first.kind, "orchard.autonomous-launch-qualification.v2");
    assert_eq!(first.schema, 2);
    assert_eq!(first.installed_usb.system, "installed");
    assert_eq!(
        first.readiness.serial_boot_id,
        first.readiness.kernel_boot_id
    );
    assert_eq!(
        first.readiness.serial_boot_id,
        first.readiness.ready_boot_id
    );
    assert_eq!(first.mounts.root.device, "/dev/applesftl0p3");
    assert_eq!(
        first.mounts.root.filesystem_uuid,
        "22222222-2222-4222-8222-222222222222"
    );
    assert_eq!(first.mounts.boot.device, "/dev/applesftl0p4");
    assert_eq!(
        first.mounts.boot.partuuid,
        "33333333-3333-4333-8333-333333333333"
    );
    assert_eq!(first.autoboot.chosen, chosen());
    assert_eq!(first.readiness.size, 110);
    assert_eq!(first.autoboot.bls_path, format!("/loader/entries/{ENTRY}.conf"));
    assert!(first.autoboot.kernel_command_line.contains("root=PARTUUID="));
    assert!(!first.proxy_opened);

    let metadata = fs::symlink_metadata(directory.join(RECEIPT)).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o600);
    assert_eq!(metadata.nlink(), 1);
    let lock = fs::symlink_metadata(directory.join(LOCK)).unwrap();
    assert_eq!(lock.permissions().mode() & 0o7777, 0o600);
    assert_eq!(lock.nlink(), 1);
}

#[test]
fn install_guard_persists_beside_its_locked_completed_journal() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");
    let expected_completion = store.completed_run_receipt().unwrap();
    let expected_route = store.journal().binding.routes.linux.clone();
    let guard = InstallGuard::new(
        store,
        collected_ticket(&directory),
        identity(Operation::OrchardInstall),
    )
    .unwrap();
    assert_eq!(guard.completed_run_receipt().unwrap(), expected_completion);
    assert_eq!(guard.retained_linux_route().unwrap(), expected_route);

    let journal = guard.journal().unwrap();
    let persisted = guard.persist_autonomous_launch(&launch()).unwrap();
    assert_eq!(open(&directory, &journal).unwrap(), persisted);
    assert!(directory.join(RECEIPT).is_file());
}

#[test]
fn completed_run_restarts_into_v2_qualification_without_phase_replay() {
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().join("state");
    let target = binding("12345678-1234-4234-8234-123456789abc").target;
    let lease =
        run_discovery::open_or_create(&state, &target, RunPurpose::InstallAndQualify).unwrap();
    assert_eq!(lease.disposition(), RunDisposition::New);
    let run_id = lease.run_id().to_owned();
    let journal_directory = lease.journal_directory().to_owned();
    let store = complete_store(&journal_directory, &run_id);
    let before = store.journal().clone();
    let attempts: Vec<_> = before
        .phases
        .iter()
        .map(|phase| phase.attempts.len())
        .collect();
    assert_eq!(attempts, vec![1; journal::OPERATIONS.len()]);
    let guard = InstallGuard::new(
        store,
        collected_ticket(&journal_directory),
        identity(Operation::OrchardInstall),
    )
    .unwrap();
    let qualified = QualificationRun::retain(lease, guard).unwrap();
    assert_eq!(qualified.run_id(), run_id);
    assert_eq!(qualified.directory().file_name().unwrap(), run_id.as_str());
    assert_eq!(
        qualified.state().unwrap(),
        QualificationState::LaunchRequired(before.binding.routes.linux)
    );

    let first = qualified.record(&launch()).unwrap();
    assert_eq!(first.schema, 2);
    assert_eq!(first.autoboot.chosen.len(), 7);
    assert!(!first.proxy_opened);
    assert_eq!(
        qualified.state().unwrap(),
        QualificationState::Qualified(first.clone())
    );
    drop(qualified);

    let lease =
        run_discovery::open_or_create(&state, &target, RunPurpose::InstallAndQualify).unwrap();
    assert_eq!(lease.disposition(), RunDisposition::ResumeQualification);
    let expected = binding(&run_id);
    let store = Store::open(lease.journal_directory(), &expected).unwrap();
    assert_eq!(
        store
            .journal()
            .phases
            .iter()
            .map(|phase| phase.attempts.len())
            .collect::<Vec<_>>(),
        attempts
    );
    let guard = InstallGuard::new(
        store,
        collected_ticket(lease.journal_directory()),
        identity(Operation::OrchardInstall),
    )
    .unwrap();
    let resumed = QualificationRun::retain(lease, guard).unwrap();
    assert_eq!(
        resumed.state().unwrap(),
        QualificationState::Qualified(first.clone())
    );
    let equal_retry = resumed.record(&launch()).unwrap();
    assert_eq!(equal_retry, first);
    assert_eq!(
        resumed
            .install_guard()
            .journal()
            .unwrap()
            .phases
            .iter()
            .map(|phase| phase.attempts.len())
            .collect::<Vec<_>>(),
        attempts
    );
}

#[test]
fn refuses_proxy_boot_id_chosen_loader_and_mount_drift() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");

    let mut proxy = launch();
    proxy.proxy_opened = true;
    assert!(persist(&directory, store.journal(), &proxy).is_err());

    let mut boot = launch();
    boot.ready_boot_id = "22345678-1234-4abc-8def-123456789abc".into();
    assert!(persist(&directory, store.journal(), &boot).is_err());

    let mut entry = launch();
    entry.bls_entry = "omarchy-a-11111111-another-kernel".into();
    entry.bls_entry_path = format!("/loader/entries/{}.conf", entry.bls_entry);
    entry.chosen.insert(BLS_ENTRY.into(), entry.bls_entry.clone());
    entry.chosen.insert(BLS_ENTRY_PATH.into(), entry.bls_entry_path.clone());
    assert!(persist(&directory, store.journal(), &entry).is_err());

    let mut raw_chosen = launch();
    raw_chosen.chosen.insert(MAP_RUNS.into(), "43".into());
    assert!(persist(&directory, store.journal(), &raw_chosen).is_err());

    let mut ready_bytes = launch();
    ready_bytes.ready_size += 1;
    assert!(persist(&directory, store.journal(), &ready_bytes).is_err());

    let mut path = launch();
    path.bls_entry_path = "/loader/entries/omarchy-a-11111111-another-kernel.conf".into();
    path.chosen.insert(BLS_ENTRY_PATH.into(), path.bls_entry_path.clone());
    assert!(persist(&directory, store.journal(), &path).is_err());

    let mut nonprintable_id = launch();
    nonprintable_id.bls_entry = "omarchy\u{200b}-a".into();
    nonprintable_id
        .chosen
        .insert(BLS_ENTRY.into(), nonprintable_id.bls_entry.clone());
    assert!(persist(&directory, store.journal(), &nonprintable_id).is_err());

    let mut nonprintable_path = launch();
    nonprintable_path.bls_entry_path = "/loader/entries/omarchy\u{2028}-a.conf".into();
    nonprintable_path.chosen.insert(
        BLS_ENTRY_PATH.into(),
        nonprintable_path.bls_entry_path.clone(),
    );
    assert!(persist(&directory, store.journal(), &nonprintable_path).is_err());

    let mut command = launch();
    command.kernel_command_line.push_str(" debug");
    assert!(persist(&directory, store.journal(), &command).is_err());

    let mut mount = launch();
    mount.root_filesystem = "vfat".into();
    assert!(persist(&directory, store.journal(), &mount).is_err());

    let mut root_uuid = launch();
    root_uuid.root_filesystem_uuid = "44444444-4444-4444-8444-444444444444".into();
    assert!(persist(&directory, store.journal(), &root_uuid).is_err());

    let mut boot_partuuid = launch();
    boot_partuuid.boot_partuuid = "44444444-4444-4444-8444-444444444444".into();
    assert!(persist(&directory, store.journal(), &boot_partuuid).is_err());

    let mut loader = launch();
    loader.m1n1_artifact_sha256 = D.into();
    assert!(persist(&directory, store.journal(), &loader).is_err());
    assert!(!directory.join(RECEIPT).exists());
}

#[test]
fn old_install_terminal_preserves_its_digest_and_cannot_authorize_new_evidence() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");
    let mut journal = store.journal().clone();
    let terminal = journal.phases.last_mut().unwrap().attempts.last_mut().unwrap().terminal.as_mut().unwrap();
    terminal.installed_entry = None;
    assert!(serde_json::to_value(&terminal).unwrap().get("installed_entry").is_none());
    let mut legacy = launch();
    legacy.bls_entry = "omarchy-a".into();
    legacy.bls_entry_path = "/loader/entries/omarchy-a.conf".into();
    legacy.chosen.insert(BLS_ENTRY.into(), legacy.bls_entry.clone());
    legacy.chosen.insert(BLS_ENTRY_PATH.into(), legacy.bls_entry_path.clone());
    assert_eq!(persist(&directory, &journal, &legacy).unwrap_err().code, Code::Refused);
    let previous = build(&journal, &legacy).unwrap();
    persist_new(&directory, &directory.join(RECEIPT), &previous).unwrap();
    assert_eq!(open(&directory, &journal).unwrap(), previous);
    assert_eq!(persist(&directory, &journal, &legacy).unwrap(), previous);
}

#[test]
fn refuses_incomplete_install_and_keeps_existing_evidence_immutable() {
    let temporary = tempfile::tempdir().unwrap();
    let incomplete_directory = temporary.path().join("incomplete");
    let incomplete = Store::create(
        &incomplete_directory,
        binding("12345678-1234-4234-8234-123456789abc"),
    )
    .unwrap();
    assert!(persist(&incomplete_directory, incomplete.journal(), &launch()).is_err());

    let directory = temporary.path().join("complete");
    let complete = complete_store(&directory, "22345678-1234-4234-8234-123456789abc");
    persist(&directory, complete.journal(), &launch()).unwrap();
    let before = fs::read(directory.join(RECEIPT)).unwrap();
    let mut changed = launch();
    changed.boot_id = "22345678-1234-4abc-8def-123456789abc".into();
    changed.kernel_boot_id = changed.boot_id.clone();
    changed.ready_boot_id = changed.boot_id.clone();
    assert!(persist(&directory, complete.journal(), &changed).is_err());
    assert_eq!(fs::read(directory.join(RECEIPT)).unwrap(), before);
}

#[test]
fn reopen_rejects_tampering_and_a_valid_installed_identity_swap() {
    let temporary = tempfile::tempdir().unwrap();
    let first_directory = temporary.path().join("first");
    let first = complete_store(&first_directory, "12345678-1234-4234-8234-123456789abc");
    persist(&first_directory, first.journal(), &launch()).unwrap();
    let path = first_directory.join(RECEIPT);
    let bytes = fs::read(&path).unwrap();
    let changed = String::from_utf8(bytes)
        .unwrap()
        .replace("\"sftl_map_runs\":42", "\"sftl_map_runs\":43");
    fs::write(&path, changed).unwrap();
    assert!(open(&first_directory, first.journal()).is_err());

    let second_directory = temporary.path().join("second");
    let second = complete_store(&second_directory, "22345678-1234-4234-8234-123456789abc");
    let mut another_device = launch();
    another_device.installed_location = "0x2220000".into();
    another_device.installed_product = Some("Another installed unit".into());
    persist(&second_directory, second.journal(), &another_device).unwrap();

    fs::remove_file(&path).unwrap();
    fs::copy(second_directory.join(RECEIPT), &path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(open(&first_directory, first.journal()).is_err());
}

#[test]
fn reopen_rejects_journal_route_proxy_boot_and_mount_swaps() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");
    let original = persist(&directory, store.journal(), &launch()).unwrap();

    let other_directory = temporary.path().join("other");
    let other = complete_store(&other_directory, "22345678-1234-4234-8234-123456789abc");
    assert!(open(&directory, other.journal()).is_err());

    let mut changed_route = store.journal().clone();
    changed_route.binding.routes.linux.orchard_revision = "f".repeat(40);
    changed_route.binding.routes.linux.boot_payload_sha256 =
        linux_boot_payload_sha256(&changed_route.binding).unwrap();
    assert!(open(&directory, &changed_route).is_err());

    for changed in [
        {
            let mut value = original.clone();
            value.proxy_opened = true;
            value
        },
        {
            let mut value = original.clone();
            value.readiness.ready_boot_id = "22345678-1234-4abc-8def-123456789abc".into();
            value
        },
        {
            let mut value = original.clone();
            value.mounts.root.filesystem = "vfat".into();
            value
        },
        {
            let mut value = original.clone();
            value.readiness.shell_uid = 0;
            value.readiness.wayland_socket_uid = 0;
            value
        },
    ] {
        let mut sealed = changed;
        sealed.receipt_sha256 = receipt_digest(&sealed).unwrap();
        fs::write(directory.join(RECEIPT), canonical_receipt(&sealed)).unwrap();
        assert!(open(&directory, store.journal()).is_err());
    }
}

fn canonical_receipt(receipt: &QualificationReceipt) -> Vec<u8> {
    canonical_bytes(&serde_json::to_value(receipt).unwrap()).unwrap()
}

#[test]
fn symlinks_hardlinks_and_non_private_directories_are_rejected() {
    let temporary = tempfile::tempdir().unwrap();
    let symlink_directory = temporary.path().join("symlink");
    let symlink_store = complete_store(&symlink_directory, "12345678-1234-4234-8234-123456789abc");
    let outside = temporary.path().join("outside");
    fs::write(&outside, b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, symlink_directory.join(RECEIPT)).unwrap();
    assert!(persist(&symlink_directory, symlink_store.journal(), &launch()).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"outside");

    let hardlink_directory = temporary.path().join("hardlink");
    let hardlink_store =
        complete_store(&hardlink_directory, "22345678-1234-4234-8234-123456789abc");
    persist(&hardlink_directory, hardlink_store.journal(), &launch()).unwrap();
    fs::hard_link(
        hardlink_directory.join(RECEIPT),
        temporary.path().join("extra-link"),
    )
    .unwrap();
    assert!(open(&hardlink_directory, hardlink_store.journal()).is_err());

    let private_directory = temporary.path().join("mode");
    let private_store = complete_store(&private_directory, "32345678-1234-4234-8234-123456789abc");
    fs::set_permissions(&private_directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(persist(&private_directory, private_store.journal(), &launch()).is_err());
}

#[test]
fn receipt_read_rejects_named_inode_replacement_and_post_open_hardlink() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("run");
    let store = complete_store(&directory, "12345678-1234-4234-8234-123456789abc");
    persist(&directory, store.journal(), &launch()).unwrap();
    let receipt = directory.join(RECEIPT);
    let replacement = directory.join("replacement.json");
    let original = fs::read(&receipt).unwrap();

    assert!(read_bounded_with(&receipt, || {
        fs::rename(&receipt, directory.join("old.json")).unwrap();
        fs::write(&replacement, &original).unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &receipt).unwrap();
    })
    .is_err());

    fs::remove_file(&receipt).unwrap();
    fs::rename(directory.join("old.json"), &receipt).unwrap();
    let alias = directory.join("receipt-alias.json");
    assert!(read_bounded_with(&receipt, || {
        fs::hard_link(&receipt, &alias).unwrap();
    })
    .is_err());
}

#[test]
fn persistence_failures_leave_absent_or_complete_evidence() {
    let temporary = tempfile::tempdir().unwrap();

    let early_directory = temporary.path().join("early");
    let early_store = complete_store(&early_directory, "12345678-1234-4234-8234-123456789abc");
    let early_receipt = build(early_store.journal(), &launch()).unwrap();
    let early_target = early_directory.join(RECEIPT);
    assert!(
        persist_new_with(&early_directory, &early_target, &early_receipt, |stage| {
            if stage == PersistStage::TempFsync {
                Err(Error::new(Code::Io, "injected pre-publish failure"))
            } else {
                Ok(())
            }
        },)
        .is_err()
    );
    assert!(!early_target.exists());

    let published_directory = temporary.path().join("published");
    let published_store =
        complete_store(&published_directory, "22345678-1234-4234-8234-123456789abc");
    let published_receipt = build(published_store.journal(), &launch()).unwrap();
    let published_target = published_directory.join(RECEIPT);
    assert!(persist_new_with(
        &published_directory,
        &published_target,
        &published_receipt,
        |stage| {
            if stage == PersistStage::Published {
                Err(Error::new(Code::Io, "injected post-publish failure"))
            } else {
                Ok(())
            }
        },
    )
    .is_err());
    assert_eq!(
        persist(&published_directory, published_store.journal(), &launch()).unwrap(),
        published_receipt
    );
    assert_eq!(
        open(&published_directory, published_store.journal()).unwrap(),
        published_receipt
    );
}
