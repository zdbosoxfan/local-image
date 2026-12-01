//! Catalog writes through [`crate::FsStore`] and the journal: settings and snapshots use the shared
//! atomic writer, writes keep destination links and update their resolved targets, and a linked log
//! or snapshot is edited, recovered or refused without the link being replaced. The writers
//! themselves are tested in `li-fs`.
use li_fs::fail_writes_after;

mod store_writer_tests {
    use super::*;
    use crate::Store;
    use std::fs;
    #[test]
    fn fs_store_uses_shared_atomic_writer_for_settings_and_snapshots() {
        let root = std::env::temp_dir().join(format!("li-store-safe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut store = crate::FsStore::open(&root).unwrap();
        store.write_atomic("prefs.json", b"previous").unwrap();
        let fault = fail_writes_after(3);
        assert!(store.write_atomic("prefs.json", b"replacement").is_err());
        assert!(store.write_atomic_with("prefs.json", &mut |w| w.write_all(b"snapshot")).is_err());
        drop(fault);
        assert_eq!(store.read("prefs.json").unwrap().unwrap(), b"previous");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(unix)]
mod store_link_tests {
    use crate::{FsStore, Store};

    #[test]
    fn catalog_writes_preserve_links_and_update_resolved_targets() {
        use std::{fs, os::unix::fs::symlink};

        let root = std::env::temp_dir().join(format!("lc-store-linked-targets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let library = root.join("library");
        let moved = root.join("moved");
        fs::create_dir_all(&moved).unwrap();
        let mut store = FsStore::open(&library).unwrap();
        for name in ["catalog.log", "catalog.snap", "catalog.log.damaged-1"] {
            let target = moved.join(name);
            let link = library.join(name);
            let relative = std::path::Path::new("../moved").join(name);
            fs::write(&target, b"old").unwrap();
            symlink(&relative, &link).unwrap();

            store.write_atomic(name, b"replacement").unwrap();
            assert_eq!(fs::read_link(&link).unwrap(), relative);
            assert_eq!(fs::read(&target).unwrap(), b"replacement");
            store.append(name, b" appended").unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"replacement appended");
            store.truncate(name, 3).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"rep");
            let length = store
                .write_atomic_with(name, &mut |writer| {
                    assert_eq!(fs::read(&target)?, b"rep");
                    assert_eq!(fs::read_dir(&library)?.count(), 1, "staging stays outside the library");
                    assert_eq!(fs::read_dir(&moved)?.count(), 2, "staging is beside the resolved target");
                    writer.write_all(b"streamed")
                })
                .unwrap();
            assert_eq!(length, 8);
            assert_eq!(fs::read(&target).unwrap(), b"streamed");
            {
                let _fault = super::fail_writes_after(3);
                let error = store.write_atomic(name, b"replacement").unwrap_err();
                assert!(error.to_string().contains("injected"), "{error}");
                let error = store.write_atomic_with(name, &mut |writer| writer.write_all(b"replacement")).unwrap_err();
                assert!(error.to_string().contains("injected"), "{error}");
            }
            assert_eq!(fs::read_link(&link).unwrap(), relative);
            assert_eq!(fs::read(&target).unwrap(), b"streamed");
            assert_eq!(fs::read_dir(&library).unwrap().count(), 1);
            assert_eq!(fs::read_dir(&moved).unwrap().count(), 1, "failed staging files are removed");
            fs::remove_file(link).unwrap();
            fs::remove_file(target).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_writes_preserve_destination_links_and_refuse_staging_links() {
        use li_fs::{AtomicFs, RealFs};

        let dir = std::env::temp_dir().join(format!("lc-store-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        let mut store = FsStore::open(&dir).unwrap();
        for name in ["catalog.log", "catalog.snap", "catalog.log.damaged-1"] {
            std::fs::write(&target, b"keep").unwrap();
            std::os::unix::fs::symlink(&target, dir.join(name)).unwrap();
            store.append(name, b"appended").unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"keepappended");
            store.truncate(name, 0).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"");
            store.write_atomic(name, b"replacement").unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"replacement");
            store.write_atomic_with(name, &mut |w| w.write_all(b"streamed")).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"streamed");
            assert_eq!(std::fs::read_link(dir.join(name)).unwrap(), target);
            std::fs::remove_file(dir.join(name)).unwrap();
            store.append(name, b"abc").unwrap();
            store.truncate(name, 1).unwrap();
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"a");
            store.write_atomic(name, b"new").unwrap();
            store.write_atomic_with(name, &mut |w| w.write_all(b"streamed")).unwrap();
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"streamed");
        }
        let staging = dir.join("catalog.snap.tmp");
        std::os::unix::fs::symlink(&target, &staging).unwrap();
        assert_eq!(RealFs.write_new(&staging, b"replacement").unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"streamed");
        assert_eq!(std::fs::read_link(&staging).unwrap(), target);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(unix)]
mod journal_link_tests {
    use crate::journal::{LOG, SNAPSHOT, encode_record};
    use crate::{FsStore, Journal, Op};
    use std::{fs, os::unix::fs::symlink, path::PathBuf};

    fn library(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("lc-journal-links-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (mut journal, catalog, _) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        journal.snapshot(&catalog).unwrap();
        root
    }

    #[test]
    fn unrelated_log_link_is_untouched_and_blocks_edits_and_close() {
        let root = library("unrelated");
        let target = root.join("notes.txt");
        let bytes = b"These are unrelated notes, not a catalog.";
        fs::write(&target, bytes).unwrap();
        fs::remove_file(root.join(LOG)).unwrap();
        symlink(&target, root.join(LOG)).unwrap();
        let snapshot = fs::read(root.join(SNAPSHOT)).unwrap();
        let (mut journal, catalog, _) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        let op = Op::Batch { ops: vec![] };
        let error = journal.append(&[op]).unwrap_err().to_string();
        assert!(error.contains(&root.join(LOG).display().to_string()) && error.contains(&target.display().to_string()), "{error}");
        assert_eq!(journal.snapshot(&catalog).unwrap_err().to_string(), error);
        assert_eq!(journal.snapshot_with_unlogged(&catalog, 1).unwrap_err().to_string(), error);
        assert_eq!(journal.snapshot_in_background(&catalog).unwrap_err().to_string(), error);
        assert_eq!(fs::read(root.join(SNAPSHOT)).unwrap(), snapshot);
        assert_eq!(fs::read(&target).unwrap(), bytes);
        drop(journal);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn planted_damage_copy_blocks_repair_edits_and_close() {
        let root = library("damage-copy");
        let op = Op::Batch { ops: vec![] };
        let bytes = format!("{}\nbad record\n{}\n", encode_record(1, &op).unwrap(), encode_record(2, &op).unwrap());
        fs::write(root.join(LOG), &bytes).unwrap();
        let target = root.join("notes.txt");
        fs::write(&target, b"keep my notes").unwrap();
        let copy = root.join("catalog.log.damaged-1");
        symlink(&target, &copy).unwrap();
        let snapshot = fs::read(root.join(SNAPSHOT)).unwrap();
        let (mut journal, catalog, _) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keep my notes");
        let error = journal.append(&[op]).unwrap_err().to_string();
        assert!(error.contains(&copy.display().to_string()) && error.contains(&target.display().to_string()), "{error}");
        assert_eq!(journal.snapshot(&catalog).unwrap_err().to_string(), error);
        assert_eq!(journal.snapshot_in_background(&catalog).unwrap_err().to_string(), error);
        assert_eq!(fs::read(root.join(LOG)).unwrap(), bytes.as_bytes());
        assert_eq!(fs::read(root.join(SNAPSHOT)).unwrap(), snapshot);
        assert_eq!(fs::read(&target).unwrap(), b"keep my notes");
        drop(journal);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relocated_log_supports_edits_compaction_and_torn_tail_recovery() {
        let root = library("relocated");
        let moved = root.join("another-disk");
        fs::create_dir(&moved).unwrap();
        let target = moved.join(LOG);
        fs::rename(root.join(LOG), &target).unwrap();
        let link = root.join(LOG);
        symlink(&target, &link).unwrap();
        let op = Op::Batch { ops: vec![] };
        let (mut journal, mut catalog, _) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        catalog.apply(op.clone()).unwrap();
        journal.append(std::slice::from_ref(&op)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), format!("{}\n", encode_record(1, &op).unwrap()).as_bytes());
        journal.snapshot_in_background(&catalog).unwrap();
        journal.wait().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"");
        drop(journal);
        let fragment = b"{\"seq\":2,\"cr";
        fs::write(&target, fragment).unwrap();
        let (mut journal, catalog, report) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        assert_eq!(report.torn_bytes, fragment.len() as u64);
        assert_eq!(fs::read(&target).unwrap(), b"");
        journal.append(std::slice::from_ref(&op)).unwrap();
        drop(journal);
        let record = format!("{}\n", encode_record(2, &op).unwrap());
        fs::write(&target, format!("{record}crash residue")).unwrap();
        let (mut journal, _, report) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        assert_eq!(report.replayed, 1);
        assert_eq!(report.torn_bytes, 13);
        assert_eq!(fs::read(&target).unwrap(), record.as_bytes());
        journal.snapshot(&catalog).unwrap();
        assert_eq!(fs::read_link(link).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"");
        drop(journal);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn linked_log_accepts_only_records_blank_lines_and_crash_residue() {
        let op = Op::Batch { ops: vec![] };
        let record = encode_record(1, &op).unwrap();
        let gap = encode_record(3, &op).unwrap();
        let cases = [
            ("empty", String::new(), true),
            ("blank", "\n \r\n".into(), true),
            ("first-torn", "{\"seq\":".into(), true),
            ("complete", record.clone(), true),
            ("later-torn", format!("{record}\nresidue"), true),
            ("blank-residue", format!("{record}\n "), true),
            ("text", "notes\n".into(), false),
            ("blank-tail", " ".into(), false),
            ("blank-text", "\nnotes".into(), false),
            ("bad-terminated", format!("{record}\nresidue\n"), false),
            ("gap", format!("{record}\n{gap}\n"), false),
        ];
        for (tag, bytes, valid) in cases {
            let root = library(tag);
            let target = root.join("target");
            fs::write(&target, &bytes).unwrap();
            fs::remove_file(root.join(LOG)).unwrap();
            symlink(&target, root.join(LOG)).unwrap();
            let (mut journal, catalog, report) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
            assert_eq!(report.write_refusal.is_none(), valid, "{tag}: {report:?}");
            if valid {
                journal.append(std::slice::from_ref(&op)).unwrap();
                let saved = fs::read_to_string(&target).unwrap();
                assert!(saved.lines().all(|line| line.trim().is_empty() || crate::journal::decode_record(line).is_some()), "{tag}: {saved}");
                journal.snapshot(&catalog).unwrap();
                assert_eq!(fs::read(&target).unwrap(), b"");
            } else {
                assert!(journal.append(std::slice::from_ref(&op)).is_err(), "{tag}");
                assert!(journal.snapshot(&catalog).is_err(), "{tag}");
                assert_eq!(fs::read(&target).unwrap(), bytes.as_bytes(), "{tag}");
            }
            assert_eq!(fs::read_link(root.join(LOG)).unwrap(), target);
            drop(journal);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn linked_log_unknown_ops_are_refused_untouched() {
        use crate::CatalogError;

        let body = r#"{"op":"fromTheFuture"}"#;
        let future = format!("{{\"seq\":1,\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes()));
        for prefix in ["", "bad record\n"] {
            let root = library("newer-log");
            let target = root.join("moved-log");
            let bytes = format!("{prefix}{future}");
            fs::write(&target, &bytes).unwrap();
            fs::remove_file(root.join(LOG)).unwrap();
            symlink(&target, root.join(LOG)).unwrap();
            let snapshot = fs::read(root.join(SNAPSHOT)).unwrap();

            let error = Journal::open(Box::new(FsStore::open(&root).unwrap())).err();
            assert_eq!(fs::read(&target).unwrap(), bytes.as_bytes());
            assert_eq!(fs::read(root.join(SNAPSHOT)).unwrap(), snapshot);
            assert_eq!(fs::read_link(root.join(LOG)).unwrap(), target);
            assert!(matches!(error, Some(CatalogError::Newer(_))), "{prefix:?}: {error:?}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn linked_snapshot_versions_are_refused_untouched() {
        use crate::{CatalogError, journal::VERSION};

        for version in [VERSION + 1, VERSION - 1] {
            let root = library("snapshot-version");
            let link = root.join(SNAPSHOT);
            let target = root.join("moved-snapshot");
            let mut snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&link).unwrap()).unwrap();
            snapshot["version"] = version.into();
            let bytes = serde_json::to_vec(&snapshot).unwrap();
            fs::write(&target, &bytes).unwrap();
            fs::remove_file(&link).unwrap();
            symlink(&target, &link).unwrap();
            let log = fs::read(root.join(LOG)).unwrap();

            let error = Journal::open(Box::new(FsStore::open(&root).unwrap())).err();
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert_eq!(fs::read(root.join(LOG)).unwrap(), log);
            assert_eq!(fs::read_link(&link).unwrap(), target);
            if version > VERSION {
                assert!(matches!(error, Some(CatalogError::Newer(_))), "{error:?}");
            } else {
                assert!(matches!(error, Some(CatalogError::Older(_))), "{error:?}");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn snapshot_links_require_a_decodable_catalog() {
        let root = library("snapshot");
        let link = root.join(SNAPSHOT);
        let target = root.join("moved-snapshot");
        fs::rename(&link, &target).unwrap();
        symlink(&target, &link).unwrap();
        let (mut journal, catalog, _) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        journal.snapshot(&catalog).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), target);
        drop(journal);
        fs::write(&target, b"not a snapshot").unwrap();
        let (mut journal, catalog, report) = Journal::open(Box::new(FsStore::open(&root).unwrap())).unwrap();
        assert!(report.write_refusal.as_ref().unwrap().contains(&target.display().to_string()));
        assert!(journal.snapshot(&catalog).is_err());
        assert!(journal.append(&[Op::Batch { ops: vec![] }]).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"not a snapshot");
        drop(journal);
        fs::remove_dir_all(root).unwrap();
    }
}
