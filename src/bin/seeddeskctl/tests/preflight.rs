use super::support::{hold_vm_acceptance_slot, release_vm_acceptance_slot};
use crate::preflight::host::{validate_connected_drm_cards, UDISKS_SYSTEMD_UNIT_PATH};
use crate::preflight::isolation::verify_isolated_validation_mounts_at;
use crate::preflight::packages::{self, Tier};
use crate::session::host::{
    logind_session_claims_vt, parse_logind_session, select_host_desktop_session,
};
use crate::trust::{validate_stable_system_path_entry, StablePathMetadata, StableSystemEntryKind};
use seeddesk::vm_slots::MAX_VM_SLOT_COUNT;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::fs::OpenOptions;
use std::path::Path;

#[test]
fn account_settings_host_artifacts_use_only_native_self_service_authority() {
    use crate::preflight::host::verify_account_settings_contract_with;
    let executables = std::cell::RefCell::new(Vec::new());
    let files = std::cell::RefCell::new(Vec::new());
    verify_account_settings_contract_with(
        |program, need| {
            executables
                .borrow_mut()
                .push((program.candidates, need.to_owned()));
            Ok(())
        },
        |file, need| {
            files.borrow_mut().push((file.candidates, need.to_owned()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(executables.borrow().len(), 2);
    assert_eq!(
        executables.borrow()[1],
        (&["/usr/bin/passwd"][..], "account-password".into())
    );
    assert_eq!(files.borrow().len(), 5);
    assert_eq!(
        files.borrow()[4],
        (
            &["/etc/pam.d/passwd", "/usr/lib/pam.d/passwd"][..],
            "account-password".into()
        )
    );
    let rejected = verify_account_settings_contract_with(
        |_, _| anyhow::bail!("missing installed passwd"),
        |_, _| panic!("failed authority must stop the contract"),
    );
    assert!(rejected.is_err());
    for requirements in
        packages::all_profiles(include_str!("../../../../config/host-requirements.json")).unwrap()
    {
        let accounts = requirements
            .packages
            .iter()
            .find(|p| p.need_id == "account-profiles")
            .unwrap();
        assert_eq!(accounts.name, "accountsservice");
        assert!(matches!(accounts.tier, Tier::Install));
        let passwd = requirements
            .packages
            .iter()
            .find(|p| p.need_id == "account-password")
            .unwrap();
        assert!(matches!(passwd.tier, Tier::Install));
        assert!(!passwd.name.is_empty());
        assert!(passwd.not_applicable.is_none());
        assert!(
            packages::missing(std::slice::from_ref(passwd), false, &BTreeSet::new()).len() == 1
        );
        assert!(packages::missing(
            std::slice::from_ref(passwd),
            false,
            &BTreeSet::from([passwd.name.clone()])
        )
        .is_empty());
    }
}

#[allow(clippy::too_many_arguments)]
fn logind_fixture(
    id: &str,
    uid: u32,
    seat: &str,
    tty: &str,
    vt: u8,
    remote: &str,
    session_type: &str,
    class: &str,
    active: &str,
    state: &str,
    leader: u32,
) -> String {
    format!(
        "Id={id}\nUser={uid}\nSeat={seat}\nTTY={tty}\nVTNr={vt}\nRemote={remote}\nType={session_type}\nClass={class}\nActive={active}\nState={state}\nLeader={leader}\n"
    )
}

#[test]
fn logind_selection_accepts_wayland_and_x11_on_nonstandard_vts() {
    for (id, session_type, vt) in [("c2", "wayland", 6), ("4", "x11", 3)] {
        let session = parse_logind_session(
            id,
            &logind_fixture(
                id,
                1000,
                "seat0",
                &format!("tty{vt}"),
                vt,
                "no",
                session_type,
                "user",
                "yes",
                "active",
                1200,
            ),
            88,
        )
        .unwrap();
        let selected = select_host_desktop_session(1000, vt, &[session]).unwrap();
        assert_eq!(selected.id, id);
        assert_eq!(selected.vt, vt);
        assert_eq!(selected.tty, format!("tty{vt}"));
    }
}

#[test]
fn logind_selection_filters_wrong_identity_locality_seat_and_session_kind() {
    let cases = [
        ("wrong-user", 1001, "seat0", "no", "wayland", "user"),
        ("wrong-seat", 1000, "seat1", "no", "wayland", "user"),
        ("remote", 1000, "seat0", "yes", "wayland", "user"),
        ("console", 1000, "seat0", "no", "tty", "user"),
        ("manager", 1000, "seat0", "no", "wayland", "manager"),
    ];
    let mut sessions = cases
        .into_iter()
        .enumerate()
        .map(|(offset, (id, uid, seat, remote, kind, class))| {
            parse_logind_session(
                id,
                &logind_fixture(
                    id,
                    uid,
                    seat,
                    "tty6",
                    6,
                    remote,
                    kind,
                    class,
                    "yes",
                    "active",
                    1300 + u32::try_from(offset).unwrap(),
                ),
                100 + u64::try_from(offset).unwrap(),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    sessions.push(
        parse_logind_session(
            "eligible",
            &logind_fixture(
                "eligible", 1000, "seat0", "tty6", 6, "no", "x11", "user", "yes", "active", 1400,
            ),
            200,
        )
        .unwrap(),
    );
    let selected = select_host_desktop_session(1000, 6, &sessions).unwrap();
    assert_eq!(selected.id, "eligible");
}

#[test]
fn a_getty_console_never_satisfies_the_parallel_graphical_session_requirement() {
    let console = parse_logind_session(
        "7",
        &logind_fixture(
            "7", 1000, "seat0", "tty7", 7, "no", "tty", "user", "yes", "active", 1700,
        ),
        300,
    )
    .unwrap();
    let error = select_host_desktop_session(1000, 7, &[console]).unwrap_err();
    assert!(format!("{error:#}").contains("graphical session"));
}

#[test]
fn a_login_is_on_the_screen_on_any_terminal_and_of_any_type_but_only_for_its_account() {
    for (session_type, tty, vt) in [("wayland", "tty2", 2), ("tty", "tty9", 9)] {
        let login = |remote, active| {
            let state = if active == "yes" { "active" } else { "online" };
            let properties = logind_fixture(
                "c4",
                1000,
                "seat0",
                tty,
                vt,
                remote,
                session_type,
                "user",
                active,
                state,
                1900,
            );
            parse_logind_session("c4", &properties, 500).unwrap()
        };
        assert!(login("no", "yes").is_on_screen(1000, vt));
        assert!(!login("no", "yes").is_on_screen(1001, vt));
        assert!(!login("no", "yes").is_on_screen(1000, 3));
        assert!(!login("no", "no").is_on_screen(1000, vt));
        assert!(!login("yes", "yes").is_on_screen(1000, vt));
    }
}

#[test]
fn target_vt_and_inactive_graphical_sessions_are_not_return_paths() {
    let target = parse_logind_session(
        "target",
        &logind_fixture(
            "target", 1000, "seat0", "tty9", 9, "no", "wayland", "user", "yes", "active", 1800,
        ),
        400,
    )
    .unwrap();
    let inactive = parse_logind_session(
        "inactive",
        &logind_fixture(
            "inactive", 1000, "seat0", "tty6", 6, "no", "wayland", "user", "no", "online", 1801,
        ),
        401,
    )
    .unwrap();
    assert!(select_host_desktop_session(1000, 9, &[target]).is_err());
    assert!(select_host_desktop_session(1000, 6, &[inactive]).is_err());
}

#[test]
fn graphical_selection_requires_consistent_tty_vt_and_kernel_state() {
    for (tty, reported_vt, active_vt, start_ticks) in [
        ("tty5", 6, 6, 700),
        ("tty6", 5, 5, 701),
        ("tty6", 6, 5, 702),
        ("tty6", 6, 6, 0),
    ] {
        let session = parse_logind_session(
            "c2",
            &logind_fixture(
                "c2",
                1000,
                "seat0",
                tty,
                reported_vt,
                "no",
                "wayland",
                "user",
                "yes",
                "active",
                2100,
            ),
            start_ticks,
        )
        .unwrap();
        assert!(
            select_host_desktop_session(1000, active_vt, &[session]).is_err(),
            "selected tty={tty} reported_vt={reported_vt} active_vt={active_vt} start={start_ticks}"
        );
    }
}

#[test]
fn revalidation_matches_every_exact_logind_and_process_identity_field() {
    let expected_observation = parse_logind_session(
        "c2",
        &logind_fixture(
            "c2", 1000, "seat0", "tty6", 6, "no", "wayland", "user", "yes", "active", 2200,
        ),
        800,
    )
    .unwrap();
    let expected =
        select_host_desktop_session(1000, 6, std::slice::from_ref(&expected_observation)).unwrap();
    assert!(expected_observation.has_exact_identity(&expected));

    for (id, uid, seat, tty, vt, remote, kind, class, leader, start_ticks) in [
        (
            "c3", 1000, "seat0", "tty6", 6, "no", "wayland", "user", 2200, 800,
        ),
        (
            "c2", 1001, "seat0", "tty6", 6, "no", "wayland", "user", 2200, 800,
        ),
        (
            "c2", 1000, "seat1", "tty6", 6, "no", "wayland", "user", 2200, 800,
        ),
        (
            "c2", 1000, "seat0", "tty5", 5, "no", "wayland", "user", 2200, 800,
        ),
        (
            "c2", 1000, "seat0", "tty6", 6, "yes", "wayland", "user", 2200, 800,
        ),
        (
            "c2", 1000, "seat0", "tty6", 6, "no", "x11", "user", 2200, 800,
        ),
        (
            "c2", 1000, "seat0", "tty6", 6, "no", "wayland", "manager", 2200, 800,
        ),
        (
            "c2", 1000, "seat0", "tty6", 6, "no", "wayland", "user", 2201, 800,
        ),
        (
            "c2", 1000, "seat0", "tty6", 6, "no", "wayland", "user", 2200, 801,
        ),
    ] {
        let changed = parse_logind_session(
            id,
            &logind_fixture(
                id, uid, seat, tty, vt, remote, kind, class, "yes", "active", leader,
            ),
            start_ticks,
        )
        .unwrap();
        assert!(!changed.has_exact_identity(&expected));
    }
}

#[test]
fn ambiguous_graphical_sessions_are_refused_instead_of_guessed() {
    let sessions = ["c2", "c3"].map(|id| {
        parse_logind_session(
            id,
            &logind_fixture(
                id,
                1000,
                "seat0",
                "tty6",
                6,
                "no",
                "wayland",
                "user",
                "yes",
                "active",
                if id == "c2" { 1900 } else { 1901 },
            ),
            if id == "c2" { 500 } else { 501 },
        )
        .unwrap()
    });
    let error = select_host_desktop_session(1000, 6, &sessions).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("multiple eligible"));
    assert!(message.contains("cannot choose"));
}

#[test]
fn malformed_or_cross_session_logind_properties_are_rejected() {
    let valid = logind_fixture(
        "c2", 1000, "seat0", "tty6", 6, "no", "wayland", "user", "yes", "active", 2000,
    );
    assert!(parse_logind_session("c3", &valid, 600).is_err());
    assert!(parse_logind_session("--help", &valid, 600).is_err());
    assert!(parse_logind_session("c2", &valid.replace("State=active\n", ""), 600).is_err());
    assert!(parse_logind_session("c2", &(valid + "Type=x11\n"), 600).is_err());
}

#[test]
fn target_vt_ownership_parsing_is_exact_and_fails_closed() {
    assert!(logind_session_claims_vt("c2", "TTY=tty9\nVTNr=9\n", 9).unwrap());
    assert!(logind_session_claims_vt("c2", "TTY=tty9\nVTNr=6\n", 9).unwrap());
    assert!(logind_session_claims_vt("c2", "TTY=tty6\nVTNr=9\n", 9).unwrap());
    assert!(!logind_session_claims_vt("c2", "TTY=tty6\nVTNr=6\n", 9).unwrap());
    for malformed in [
        "TTY=tty9\n",
        "VTNr=9\n",
        "TTY=tty9\nVTNr=not-a-vt\n",
        "TTY=tty9\nVTNr=9\nVTNr=9\n",
        "TTY=tty9\nnot-a-property\nVTNr=9\n",
    ] {
        assert!(
            logind_session_claims_vt("c2", malformed, 9).is_err(),
            "accepted {malformed:?}"
        );
    }
}
#[test]
fn isolated_validation_mount_probe_exercises_resolver_cache_and_lock() {
    let temporary = tempfile::tempdir().unwrap();
    let resolver = temporary.path().join("resolv.conf");
    let cache = temporary.path().join("cache");
    let lock = temporary.path().join("vm-acceptance.lock");
    seeddesk_atomic_file::write(&resolver, "nameserver 127.0.0.53\n").unwrap();
    fs::create_dir(&cache).unwrap();
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&lock)
        .unwrap();

    let slots = 3;
    verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, false).unwrap();

    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    for slot in 0..slots - 1 {
        assert!(hold_vm_acceptance_slot(&held, slot));
        verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, true).unwrap();
    }
    assert!(hold_vm_acceptance_slot(&held, slots - 1));
    verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, false).unwrap();
    let error =
        verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, true).unwrap_err();
    assert!(format!("{error:#}").contains("currently busy"));
    // Kernel whole-file (`flock`) and byte-range locks are separate lock spaces, so releasing flock
    // on this fd must leave slot reservations intact; otherwise the probe would dispatch a second
    // gate to an already-booked host.
    seeddesk::lock_diagnostics::release_flock(&held).unwrap();
    let error =
        verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, true).unwrap_err();
    assert!(format!("{error:#}").contains("currently busy"));
    // Releases slots explicitly instead of closing `held` because parallel test threads fork child
    // processes that briefly inherit open fds, making reservations outlive `close()`. Close-on-kill
    // cleanup is proven in `tests/vm/test_vm_harness.py` without concurrent forks.
    for slot in 0..slots {
        assert!(release_vm_acceptance_slot(&held, slot));
    }
    verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, true).unwrap();
    drop(held);
    seeddesk_atomic_file::write(&resolver, "").unwrap();
    assert!(verify_isolated_validation_mounts_at(&resolver, &cache, &lock, slots, false).is_err());
}
#[test]
fn the_probe_reads_every_forwarding_port_range_the_harness_can_hold() {
    // Must match VM_SLOT_MAXIMUM in tests/vm/vm_acceptance/configuration.py.
    assert_eq!(MAX_VM_SLOT_COUNT, 64);
}
#[test]
fn declared_system_artifacts_require_a_stable_root_owned_chain() {
    let secure_directory = StablePathMetadata {
        uid: 0,
        mode: 0o755,
        is_symlink: false,
        is_file: false,
        is_directory: true,
    };
    let secure_regular_file = StablePathMetadata {
        uid: 0,
        mode: 0o644,
        is_symlink: false,
        is_file: true,
        is_directory: false,
    };
    validate_stable_system_path_entry(
        Path::new(UDISKS_SYSTEMD_UNIT_PATH),
        secure_regular_file,
        StableSystemEntryKind::RegularFile,
        "UDisks2 service unit",
    )
    .unwrap();
    assert!(validate_stable_system_path_entry(
        Path::new(UDISKS_SYSTEMD_UNIT_PATH),
        secure_regular_file,
        StableSystemEntryKind::Executable,
        "UDisks2 service unit"
    )
    .is_err());

    let mutable_leaf = StablePathMetadata {
        uid: 1000,
        mode: 0o755,
        is_symlink: false,
        is_file: true,
        is_directory: false,
    };
    assert!(validate_stable_system_path_entry(
        Path::new("/home/seedtest/app"),
        mutable_leaf,
        StableSystemEntryKind::Executable,
        "system app"
    )
    .is_err());
    assert!(validate_stable_system_path_entry(
        Path::new("/usr/local/bin"),
        StablePathMetadata {
            mode: 0o775,
            ..secure_directory
        },
        StableSystemEntryKind::Directory,
        "system app"
    )
    .is_err());
    assert!(validate_stable_system_path_entry(
        Path::new("/usr/bin/app"),
        StablePathMetadata {
            is_symlink: true,
            is_file: true,
            ..mutable_leaf
        },
        StableSystemEntryKind::Executable,
        "system app"
    )
    .is_err());
}

#[test]
fn preflight_accepts_outputs_spanning_multiple_drm_cards() {
    let cards = BTreeSet::from(["card0".to_owned(), "card3".to_owned()]);
    assert!(validate_connected_drm_cards(&cards, |_| true).is_empty());
}

#[test]
fn preflight_reports_each_connected_card_without_a_device_node() {
    let cards = BTreeSet::from(["card0".to_owned(), "card3".to_owned()]);
    let failures = validate_connected_drm_cards(&cards, |path| path.ends_with("card0"));
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("/dev/dri/card3"));
}

#[test]
fn preflight_requires_at_least_one_connected_output() {
    let failures = validate_connected_drm_cards(&BTreeSet::new(), |_| true);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("no connected DRM/KMS output"));
}

#[test]
fn desktop_preflight_succeeds_with_an_empty_home_and_no_provider_installations() {
    let home = tempfile::tempdir().unwrap();
    let identity = crate::session::identity::current_session_identity(home.path()).unwrap();
    crate::preflight::agents::verify_mutator_software_contract(&identity).unwrap();
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn the_compiled_in_host_requirements_declare_both_tiers() {
    let declared = packages::requirements().unwrap();
    assert!(declared
        .iter()
        .any(|package| package.name == "rustup" && package.tier == Tier::Install));
    assert!(declared
        .iter()
        .any(|package| package.name == "qemu-system-x86" && package.tier == Tier::Development));
    assert!(declared
        .iter()
        .any(|package| package.name == "libpam0g"
            && package.minimum_version.as_deref() == Some("1.4")));
}

#[test]
fn minimum_host_versions_use_debian_ordering() {
    // Native ordering is delegated to the backend, including epochs and
    // prereleases; this test uses deterministic tool outcomes on every host.
    for (code, expected) in [(0, true), (1, false)] {
        assert_eq!(
            packages::Backend::Dpkg
                .comparison_result(Some(code), "")
                .unwrap(),
            expected
        );
    }
    assert!(packages::Backend::Dpkg
        .comparison_result(Some(2), "")
        .is_err());
    for version in ["", "-y", "1.4 extra", "1.4\n", "1.4;echo"] {
        let document = serde_json::json!({"schema": 1, "packages": [
            {"name": "libpam0g", "tier": "install", "for": "unlock", "minimum_version": version}
        ]});
        assert!(
            packages::parse(&document.to_string()).is_err(),
            "{version:?}"
        );
    }
}

#[test]
fn a_fast_launch_asks_only_for_what_building_and_running_needs() {
    let declared = packages::parse(
        r#"{"schema": 1, "packages": [
            {"name": "rustup", "tier": "install", "for": "builds"},
            {"name": "libavcodec60", "tier": "install", "alternatives": ["libavcodec-extra60"], "for": "recording"},
            {"name": "gdb", "tier": "development", "for": "backtraces"}
        ]}"#,
    )
    .unwrap();
    // The alternative that cannot stand beside a package does its job.
    let installed = BTreeSet::from(["libavcodec-extra60".to_owned()]);
    let missing = |development| packages::missing(&declared, development, &installed);
    let names = |development| {
        missing(development)
            .iter()
            .map(|package| package.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(false), ["rustup"]);
    assert_eq!(names(true), ["rustup", "gdb"]);

    // Both sudo commands install every claim, so either check names the same repair.
    let fast = packages::missing_packages_finding(&missing(false)).unwrap();
    assert!(fast.contains("rustup (builds)"), "{fast}");
    assert!(fast.contains("sudo make run-fast from"), "{fast}");
    assert!(!fast.contains("apt install"), "{fast}");
    let validated = packages::missing_packages_finding(&missing(true)).unwrap();
    assert!(validated.contains("gdb ("), "{validated}");
    assert!(validated.contains("sudo make run-fast from"), "{validated}");
    assert!(!validated.contains("apt install"), "{validated}");
    assert!(packages::missing_packages_finding(&[]).is_none());
}

#[test]
fn host_requirements_refuse_what_apt_would_read_as_something_else() {
    for document in [
        r#"{"schema": 1, "packages": [{"name": "-y", "tier": "install", "for": "x"}]}"#,
        r#"{"schema": 1, "packages": [{"name": "a", "tier": "install", "alternatives": ["B"], "for": "x"}]}"#,
        r#"{"schema": 1, "packages": [{"name": "a", "tier": "later", "for": "x"}]}"#,
        r#"{"schema": 2, "packages": []}"#,
    ] {
        assert!(packages::parse(document).is_err(), "{document}");
    }
}

#[test]
fn host_identity_selects_one_compiled_profile_from_fixture_files() {
    for (text, expected) in [
        ("ID=ubuntu\nVERSION_ID=24.04\n", "ubuntu-24.04"),
        (
            "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n",
            "ubuntu-24.04",
        ),
        ("ID=arch\n", "arch"),
        (
            "ID=fedora\nVERSION_ID=44\nVARIANT_ID=workstation\n",
            "fedora-44",
        ),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("os-release");
        seeddesk_atomic_file::write(&path, text).unwrap();
        let requirements = packages::profile_from_file(&path).unwrap();
        assert_eq!(
            (requirements.id.as_str(), requirements.validated),
            (expected, true)
        );
    }
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("os-release");
    // Known families' undeclared releases resolve unvalidated.
    for (text, expected) in [
        ("ID=ubuntu\nVERSION_ID=26.04\n", "ubuntu-26.04"),
        (
            "ID=linuxmint\nVERSION_ID=220\nID_LIKE=ubuntu\nUBUNTU_CODENAME=noble\n",
            "ubuntu-noble",
        ),
        ("ID=fedora\nVERSION_ID=45\n", "fedora-45"),
    ] {
        seeddesk_atomic_file::write(&path, text).unwrap();
        let requirements = packages::profile_from_file(&path).unwrap();
        assert_eq!(
            (requirements.id.as_str(), requirements.validated),
            (expected, false)
        );
    }
    for text in [
        "ID=opensuse-tumbleweed\nID_LIKE=\"opensuse suse\"\nVERSION_ID=20261001\n",
        "ID=nobara\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=43\n",
        "ID=pop\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=24.04\nUBUNTU_CODENAME=noble\n",
    ] {
        seeddesk_atomic_file::write(&path, text).unwrap();
        let message = packages::profile_from_file(&path)
            .err()
            .unwrap()
            .to_string();
        assert!(
            message.contains("unsupported") && message.contains("HOST_DISTRIBUTIONS.md"),
            "{message}"
        );
    }
}

#[test]
fn native_library_discovery_accepts_only_declared_installed_providers() {
    for identity in [
        "ID=ubuntu\nVERSION_ID=24.04\n",
        "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("os-release");
        seeddesk_atomic_file::write(&path, identity).unwrap();
        let profile = packages::profile_from_file(&path).unwrap();
        let discovery = profile
            .packages
            .iter()
            .find(|p| p.need_id == "native-library-discovery")
            .unwrap();
        assert_eq!(discovery.name, "pkg-config");
        assert_eq!(discovery.alternatives, ["pkgconf"]);
        let dependencies = [
            (discovery.name.as_str(), None),
            (discovery.alternatives[0].as_str(), None),
        ];
        for (output, expected_missing) in [
            ("pkg-config\tii \t1.8.1-2build1\n", false),
            ("pkgconf:amd64\tii \t1.8.1-2build1\n", false),
            (
                "pkg-config\trc \t1.8.1-2build1\npkgconf\tii \t1.8.1-2build1\n",
                false,
            ),
            ("pkgconf-bin\tii \t1.8.1-2build1\n", true),
            ("pkgconf\trc \t1.8.1-2build1\n", true),
        ] {
            let installed = profile
                .backend
                .satisfied_dependencies_by(&dependencies, |tool, arguments| {
                    assert_eq!(tool, "/usr/bin/dpkg-query");
                    assert_eq!(&arguments[arguments.len() - 2..], ["pkg-config", "pkgconf"]);
                    Ok((Some(1), output.to_owned(), String::new()))
                })
                .unwrap();
            let absent = packages::missing(std::slice::from_ref(discovery), false, &installed);
            assert_eq!(!absent.is_empty(), expected_missing, "{identity}: {output}");
        }
    }
}

#[test]
fn host_profiles_validate_the_whole_document_and_reject_ambiguity() {
    let os = packages::parse_os_release("ID=arch\n").unwrap();
    let source = include_str!("../../../../config/host-requirements.json");
    let mut document: serde_json::Value = serde_json::from_str(source).unwrap();
    let duplicate = document["profiles"][1].clone();
    document["profiles"].as_array_mut().unwrap().push(duplicate);
    document["profiles"][2]["id"] = "another-arch".into();
    assert!(packages::parse_profiles(&document.to_string(), &os).is_err());
    document["profiles"].as_array_mut().unwrap().pop();
    // Even an unselected profile must not contain an incomplete mapping.
    document["profiles"][0]["packages"]
        .as_object_mut()
        .unwrap()
        .remove("source-control");
    assert!(packages::parse_profiles(&document.to_string(), &os).is_err());
    for text in ["ID=arch\nID=ubuntu\n", "ID=\"arch\n", "ID=arch extra\n"] {
        assert!(packages::parse_os_release(text).is_err(), "{text}");
    }
}

#[test]
fn package_backends_parse_versions_and_delegate_native_ordering() {
    use packages::Backend;
    for (backend, tool, arguments, output) in [
        (
            Backend::Dpkg,
            "/usr/bin/dpkg-query",
            vec![
                "-W",
                "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n",
                "pam",
                "absent",
            ],
            "pam\tii \t1.7.2-2\n",
        ),
        (
            Backend::Pacman,
            "/usr/bin/pacman",
            vec!["-Q", "--", "pam", "absent"],
            "pam 1.7.2-2\n",
        ),
    ] {
        let found = backend
            .installed_versions_by(&["pam", "absent"], |actual_tool, actual_args| {
                assert_eq!(actual_tool, tool);
                assert_eq!(actual_args, arguments);
                let stderr = if backend == Backend::Pacman {
                    "error: package 'absent' was not found\n"
                } else {
                    ""
                };
                Ok((Some(1), output.into(), stderr.into()))
            })
            .unwrap();
        assert_eq!(found, BTreeMap::from([("pam".into(), "1.7.2-2".into())]));
        assert!(backend
            .installed_versions_by(&["pam"], |_, _| Ok((Some(2), String::new(), String::new())))
            .is_err());
        assert!(backend
            .installed_versions_by(&["pam"], |_, _| anyhow::bail!("fixture tool unavailable"))
            .is_err());
    }
    let versions = Backend::Dpkg.versions("pam:amd64\tii \t1.5\nold\trc \t9\nbroken\n");
    assert_eq!(versions.get("pam").map(String::as_str), Some("1.5"));
    assert!(!versions.contains_key("old"));
    let versions = Backend::Pacman.versions("pam 1.7.2-2\nffmpeg 2:8.0-1\nbroken\n");
    assert_eq!(versions.get("ffmpeg").map(String::as_str), Some("2:8.0-1"));
    for (result, expected) in [("-1\n", false), ("0\n", true), ("1\n", true)] {
        assert_eq!(
            Backend::Pacman
                .version_at_least_by("1:1.7-2", "1.4", |tool, args| {
                    assert_eq!(tool, "/usr/bin/vercmp");
                    assert_eq!(args, ["1:1.7-2", "1.4"]);
                    Ok((Some(0), result.into()))
                })
                .unwrap(),
            expected
        );
    }
    assert!(Backend::Pacman.comparison_result(Some(0), "oops").is_err());
    assert!(Backend::Pacman.comparison_result(Some(1), "0").is_err());
    assert!(Backend::Dpkg
        .version_at_least_by("1.4~rc1", "1.4", |tool, args| {
            assert_eq!(tool, "/usr/bin/dpkg");
            assert_eq!(args, ["--compare-versions", "1.4~rc1", "ge", "1.4"]);
            Ok((Some(1), String::new()))
        })
        .is_ok_and(|sufficient| !sufficient));
    assert_eq!(
        Backend::Pacman.native_commands(),
        (".pkg.tar.xz", "sudo pacman -U --", "sudo pacman -R")
    );
}

#[test]
fn private_audio_providers_satisfy_the_arch_development_profile() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("os-release");
    seeddesk_atomic_file::write(&path, "ID=arch\n").unwrap();
    for identity in ["ID=arch\n", "ID=ubuntu\nVERSION_ID=24.04\n"] {
        seeddesk_atomic_file::write(&path, identity).unwrap();
        let profile = packages::profile_from_file(&path).unwrap();
        for capability in [
            "private-test-pulseaudio-server",
            "private-test-pipewire-server",
        ] {
            assert!(
                profile
                    .capabilities
                    .get(capability)
                    .is_none_or(|state| state.available),
                "{} declares {capability} unavailable",
                profile.id
            );
        }
    }
    seeddesk_atomic_file::write(&path, "ID=arch\n").unwrap();
    let mut requirements = packages::profile_from_file(&path).unwrap();
    let installed = requirements
        .packages
        .iter()
        .map(|p| p.name.clone())
        .collect::<BTreeSet<_>>();
    assert!(packages::missing(&requirements.packages, false, &installed).is_empty());
    assert!(packages::missing(&requirements.packages, true, &installed).is_empty());
    let audio = requirements
        .packages
        .iter_mut()
        .find(|p| p.need_id == "private-test-audio-server")
        .unwrap();
    assert_eq!(audio.name, "pipewire-pulse");
    assert_eq!(audio.alternatives, ["pulseaudio"]);
    audio.gap = Some("fixture capability is unavailable".to_owned());
    let missing = packages::missing(&requirements.packages, true, &installed);
    let finding = packages::finding(&missing, requirements.backend, &requirements.id).unwrap();
    assert!(finding.contains("pipewire-pulse"), "{finding}");
    assert!(!finding.contains("pacman -S"), "{finding}");
    let empty = BTreeSet::new();
    let missing = packages::missing(&requirements.packages, false, &empty);
    let finding = packages::finding(&missing, requirements.backend, &requirements.id).unwrap();
    assert!(finding.contains("sudo pacman -Syu --needed"), "{finding}");
    assert!(!finding.contains("apt"), "{finding}");
}

#[test]
fn known_family_releases_select_exactly_and_unvalidated_ones_ask_their_repositories() {
    let source = include_str!("../../../../config/host-requirements.json");
    let select =
        |text: &str| packages::parse_profiles(source, &packages::parse_os_release(text).unwrap());
    for (text, id, validated) in [
        ("ID=ubuntu\nVERSION_ID=24.04\n", "ubuntu-24.04", true),
        (
            "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n",
            "ubuntu-24.04",
            true,
        ),
        ("ID=arch\n", "arch", true),
        (
            "ID=ubuntu\nVERSION_ID=\"26.04\"\nUBUNTU_CODENAME=resolute\n",
            "ubuntu-26.04",
            false,
        ),
        (
            "ID=linuxmint\nID_LIKE=ubuntu\nVERSION_ID=23\nUBUNTU_CODENAME=resolute\n",
            "ubuntu-resolute",
            false,
        ),
        ("ID=fedora\nVERSION_ID=44\n", "fedora-44", true),
        ("ID=fedora\nVERSION_ID=45\n", "fedora-45", false),
    ] {
        let selected = select(text).unwrap();
        assert_eq!(
            (selected.id.as_str(), selected.validated),
            (id, validated),
            "{text}"
        );
    }
    // ID_LIKE alone never admits a derivative, and a member must name its release.
    for text in [
        "ID=pop\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=24.04\nUBUNTU_CODENAME=noble\n",
        "ID=ubuntu\n",
        "ID=fedora\n",
        "ID=opensuse-tumbleweed\nID_LIKE=\"opensuse suse\"\nVERSION_ID=20261001\n",
        "ID=nobara\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=43\n",
        "ID=linuxmint\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n",
    ] {
        let Err(error) = select(text) else {
            panic!("{text} was accepted");
        };
        let error = format!("{error:#}");
        assert!(
            error.contains("unsupported") && error.contains("HOST_DISTRIBUTIONS"),
            "{error}"
        );
    }
    let noble = select("ID=ubuntu\nVERSION_ID=24.04\n").unwrap();
    let resolute = select("ID=ubuntu\nVERSION_ID=26.04\n").unwrap();
    assert_eq!(resolute.family, "ubuntu");
    assert!(
        packages::unvalidated_release_by(&noble, true, |_, _| unreachable!("validated"))
            .unwrap()
            .is_none()
    );
    let index = |absent: &'static [&'static str]| {
        move |tool: &str, arguments: &[&str]| {
            if tool == "/usr/bin/apt-cache" {
                assert_eq!(arguments[0], "policy");
                let records: String = arguments[1..]
                    .iter()
                    .filter(|name| !absent.contains(name))
                    .map(|name| format!("{name}:\n  Installed: (none)\n  Candidate: 9.9-1\n"))
                    .collect();
                Ok((Some(0), records, String::new()))
            } else {
                assert_eq!(tool, "/usr/bin/dpkg");
                Ok((Some(0), String::new(), String::new()))
            }
        }
    };
    let notice = packages::unvalidated_release_by(&resolute, true, index(&[]))
        .unwrap()
        .unwrap();
    assert_eq!(notice, packages::release_notice(&resolute));
    assert!(
        notice.contains("(ubuntu-26.04)") && notice.contains("make run-fast"),
        "{notice}"
    );
    let refusal = format!(
        "{:#}",
        packages::unvalidated_release_by(
            &resolute,
            false,
            index(&["git", "pkg-config", "pkgconf"])
        )
        .unwrap_err()
    );
    for expected in [
        "SeedDesk has not been validated on this release (ubuntu-26.04) yet, and this machine's package sources do not offer everything it needs:",
        "  source-control: git, for every build and launch reads the exact commit of this checkout",
        "  native-library-discovery: pkg-config or pkgconf, for",
        "refresh them with sudo apt update and try again",
        "needs its own package names in config/host-requirements.json",
    ] {
        assert!(refusal.contains(expected), "{refusal}");
    }
}

#[test]
fn host_profile_production_validation_matches_the_shared_corpus() {
    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../config/host-profile-validation-corpus.json"
    ))
    .unwrap();
    for fixture in corpus.as_array().unwrap() {
        let result = packages::all_profiles(&fixture["document"].to_string());
        assert_eq!(
            result.is_ok(),
            fixture["valid"].as_bool().unwrap(),
            "fixture {}: {:?}",
            fixture["name"],
            result.err()
        );
    }
}

#[test]
fn pacman_only_requested_absence_lines_can_establish_missing_packages() {
    for (code, stdout, stderr, valid) in [
        (0, "pam 1.7.2-2\n", "", true),
        (
            1,
            "pam 1.7.2-2\n",
            "error: package 'missing' was not found\n",
            true,
        ),
        (
            1,
            "",
            "error: package 'pam' was not found\nerror: package 'missing' was not found\n",
            true,
        ),
        (1, "", "", false),
        (
            1,
            "",
            "error: config file /etc/pacman.conf could not be read\n",
            false,
        ),
        (
            1,
            "",
            "error: could not open database: Permission denied\n",
            false,
        ),
        (
            1,
            "pam 1.7.2-2\n",
            "error: package 'missing' was not found\nwarning: broken configuration\n",
            false,
        ),
        (1, "", "error: package 'unrequested' was not found\n", false),
        (
            1,
            "pam 1.7.2-2\n",
            "error: package 'pam' was not found\n",
            false,
        ),
        (0, "malformed\n", "", false),
        (2, "", "error: package 'missing' was not found\n", false),
    ] {
        let found = packages::Backend::Pacman.installed_versions_by(&["pam", "missing"], |_, _| {
            Ok((Some(code), stdout.into(), stderr.into()))
        });
        assert_eq!(found.is_ok(), valid, "{code}: {stderr:?}");
        if valid {
            let found = found.unwrap();
            assert_eq!(
                found.get("pam").map(String::as_str),
                (!stdout.is_empty()).then_some("1.7.2-2")
            );
            assert!(!found.contains_key("missing"));
        }
    }
}

#[test]
fn host_identity_fallback_only_hides_an_absent_primary() {
    let fixture = tempfile::tempdir().unwrap();
    let primary = fixture.path().join("etc/os-release");
    let fallback = fixture.path().join("usr/lib/os-release");
    std::fs::create_dir_all(primary.parent().unwrap()).unwrap();
    std::fs::create_dir_all(fallback.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&fallback, "ID=arch\n").unwrap();
    assert_eq!(
        packages::profile_from_files(&primary, Some(&fallback))
            .unwrap()
            .id,
        "arch"
    );
    seeddesk_atomic_file::write(&primary, "ID=ubuntu\nVERSION_ID=24.04\n").unwrap();
    assert_eq!(
        packages::profile_from_files(&primary, Some(&fallback))
            .unwrap()
            .id,
        "ubuntu-24.04"
    );
    for text in ["ID=unknown\n", "NAME=unrecognised\n", "ID=\"broken\n"] {
        seeddesk_atomic_file::write(&primary, text).unwrap();
        assert!(packages::profile_from_files(&primary, Some(&fallback)).is_err());
    }
    std::fs::remove_file(&primary).unwrap();
    std::os::unix::fs::symlink(fixture.path().join("missing"), &primary).unwrap();
    assert!(packages::profile_from_files(&primary, Some(&fallback)).is_err());
}

#[test]
fn non_applicable_needs_are_silent_and_consolidated_hints_have_one_provider() {
    let os = packages::parse_os_release("ID=arch\n").unwrap();
    let requirements = packages::parse_profiles(
        include_str!("../../../../config/host-requirements.json"),
        &os,
    )
    .unwrap();
    let policy = requirements
        .packages
        .iter()
        .find(|p| p.need_id == "namespace-policy")
        .unwrap();
    assert!(policy.not_applicable.is_some());
    assert!(packages::missing(std::slice::from_ref(policy), false, &BTreeSet::new()).is_empty());
    assert_eq!(
        requirements.install_hint(&["namespace-policy"]).unwrap(),
        ""
    );
    let compiler_needs: Vec<_> = requirements
        .packages
        .iter()
        .filter(|p| p.name == "gcc")
        .map(|p| p.need_id.as_str())
        .collect();
    assert!(compiler_needs.len() > 1);
    assert_eq!(
        requirements.install_hint(&compiler_needs).unwrap(),
        "sudo pacman -Syu --needed gcc"
    );
    assert_eq!(
        requirements.reinstall_hint(&compiler_needs).unwrap(),
        "sudo pacman -Syu gcc"
    );
    assert_eq!(
        requirements.verify_hint(&compiler_needs).unwrap(),
        "pacman -T gcc"
    );
    let missing: Vec<_> = requirements
        .packages
        .iter()
        .filter(|p| p.name == "gcc")
        .collect();
    let finding = packages::finding(&missing, requirements.backend, &requirements.id).unwrap();
    assert_eq!(finding.matches("gcc (").count(), 1, "{finding}");
    assert!(!finding.contains("gcc gcc"), "{finding}");
    assert_eq!(
        packages::Backend::Dpkg.native_commands().1,
        "sudo apt install --"
    );
}

#[test]
fn a_protected_rustup_selector_stands_for_its_missing_proxies() {
    use crate::preflight::build_command_available;
    // Fedora's rustup-init installs no cargo, rustfmt or clippy-driver proxy.
    for command in ["cargo", "rustfmt", "clippy-driver"] {
        assert!(build_command_available(command, |_| true, || false));
        assert!(build_command_available(command, |_| false, || true));
        assert!(!build_command_available(command, |_| false, || false));
    }
    assert!(!build_command_available("git", |_| false, || true));
    assert!(build_command_available(
        "git",
        |name| name == "git",
        || false
    ));
}
