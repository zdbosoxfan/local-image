//! A stem sidecar that several catalogued files share, through renames, undo and redo.

use std::path::{Path, PathBuf};

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use super::stem_shares::share_key;
use super::tests::FakeFs;
use super::{StemShare, StemShares, move_all, move_file_shared, move_file_with};
use crate::Session;
use crate::sidecar::SidecarNaming;

/// A folder on disk holding `files` (name and contents), and a library of `photos` among them (ids from 1, raws by
/// extension).
fn library(tag: &str, files: &[(&str, &str)], photos: &[&str]) -> (PathBuf, Session) {
    let dir = crate::tests_xmp::temp_dir(tag);
    for (name, contents) in files {
        std::fs::write(dir.join(name), contents).unwrap();
    }
    let mut s = Session::new();
    for (i, name) in photos.iter().enumerate() {
        let source = Source::File { path: dir.join(name).to_string_lossy().into_owned() };
        let mut photo = Photo::new(PhotoId(i as u64 + 1), source, name, "", 1, 1, "2026-01-01T00:00:00");
        if name.ends_with(".dng") || name.ends_with(".NEF") {
            photo.kind = MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    (dir, s)
}

/// Every file in `dir` with its contents, sorted by name.
fn listing(dir: &Path) -> Vec<(String, String)> {
    let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap());
    let mut files: Vec<_> = entries.map(|e| (e.file_name().into_string().unwrap(), std::fs::read_to_string(e.path()).unwrap())).collect();
    files.sort();
    files
}

fn files(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut files: Vec<_> = files.iter().map(|(name, contents)| (name.to_string(), contents.to_string())).collect();
    files.sort();
    files
}

fn has(dir: &Path, name: &str, contents: &str) -> bool {
    listing(dir).contains(&(name.to_string(), contents.to_string()))
}

fn rename(s: &mut Session, ids: &[u64], template: &str) {
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.execute("photo.rename", &json!({"ids": ids, "template": template})).unwrap();
}

fn undo(s: &mut Session) {
    s.execute("edit.undo", &json!({})).unwrap();
}

fn redo(s: &mut Session) {
    s.execute("edit.redo", &json!({})).unwrap();
}

/// `a.jpg` owns `a.xmp` beside `a.tif`.
const PAIR: [(&str, &str); 4] = [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits")];

/// On the file-system level: a stem sidecar the library gives the moving file moves although another file of the stem
/// stays, and one the other file owns stays.
#[test]
fn a_stem_sidecar_moves_with_its_owner_only() {
    let pair = [("/p/a.jpg", "Jpeg"), ("/p/a.tif", "Tiff"), ("/p/a.xmp", "Jpeg edits"), ("/p/a.tif.xmp", "Tiff edits")];
    let fs = FakeFs::new(false, &pair);
    move_file_shared(&fs, "/p/a.jpg", "/p/b.jpg", StemShare::Owner).unwrap();
    assert_eq!(fs.listing(), files(&[("/p/a.tif", "Tiff"), ("/p/a.tif.xmp", "Tiff edits"), ("/p/b.jpg", "Jpeg"), ("/p/b.xmp", "Jpeg edits")]));
    let fs = FakeFs::new(false, &pair);
    move_file_shared(&fs, "/p/a.tif", "/p/b.tif", StemShare::Sibling).unwrap();
    assert_eq!(fs.listing(), files(&[("/p/a.jpg", "Jpeg"), ("/p/a.xmp", "Jpeg edits"), ("/p/b.tif", "Tiff"), ("/p/b.tif.xmp", "Tiff edits")]));
}

/// On a case-insensitive volume (Windows, macOS) `a.XMP` answers for `a.xmp`: a renamed photo's sidecars keep the
/// spelling they have on disk, and a failure on the real spelling is the one reported.
#[test]
fn case_insensitive_renames_keep_each_sidecars_spelling() {
    let fs = FakeFs::new(true, &[("/p/a.jpg", "A"), ("/p/a.xmp", "stem"), ("/p/a.jpg.XMP", "full"), ("/p/b.jpg", "B"), ("/p/b.Xmp", "mixed")]);
    move_file_with(&fs, "/p/a.jpg", "/p/c.jpg").unwrap();
    move_file_with(&fs, "/p/b.jpg", "/p/d.jpg").unwrap();
    let after = files(&[("/p/c.jpg", "A"), ("/p/c.jpg.XMP", "full"), ("/p/c.xmp", "stem"), ("/p/d.jpg", "B"), ("/p/d.xmp", "mixed")]);
    assert_eq!(fs.listing(), after);
    // the move of the sidecar's real spelling is the one attempted (and here fails): the photo goes back
    *fs.fail.borrow_mut() = vec!["/p/c.xmp".into()];
    let e = move_file_with(&fs, "/p/c.jpg", "/p/a.jpg").unwrap_err();
    assert!(e.message.replace('\\', "/").contains("rename /p/c.xmp: injected failure"), "{e}");
    assert!(!e.moved);
    assert_eq!(fs.listing(), after);
}

/// Of two catalogued files sharing a stem, the stem sidecar goes only with the file that owns it (a raw first, then the
/// file name). Renaming the other file takes only its own `<file>.xmp` and no copy of the owner's packet; renaming the
/// owner takes the stem sidecar along instead of leaving a copy for the other file to read. Undo and redo too.
#[test]
fn a_shared_stem_sidecar_follows_only_its_owner() {
    // in the raw pair the owner is not the first by file name
    for (owner, other) in [("jpg", "tif"), ("NEF", "JPG")] {
        let name = |stem: &str, ending: &str| format!("{stem}.{ending}");
        let own = |stem: &str| [(name(stem, owner), "owner photo"), (name(stem, "xmp"), "owner edits")];
        let others = |stem: &str| [(name(stem, other), "other photo"), (format!("{stem}.{other}.xmp"), "other edits")];
        for (ids, owner_stem, other_stem) in [(&[2][..], "IMG_1", "Keeper"), (&[1][..], "Keeper", "IMG_1"), (&[1, 2][..], "Keeper", "Keeper")] {
            let at = |owner_stem: &str, other_stem: &str| {
                let all = [own(owner_stem), others(other_stem)].concat();
                files(&all.iter().map(|(name, contents)| (name.as_str(), *contents)).collect::<Vec<_>>())
            };
            let before = at("IMG_1", "IMG_1");
            let on_disk: Vec<(&str, &str)> = before.iter().map(|(name, contents)| (name.as_str(), contents.as_str())).collect();
            let (dir, mut s) = library("stem-share-owner", &on_disk, &[&name("IMG_1", owner), &name("IMG_1", other)]);
            // the sidecars as Save Metadata to File names them: the stem one is the owner's
            assert_eq!([PhotoId(1), PhotoId(2)].map(|id| s.sidecar_naming(id)), [SidecarNaming::Stem, SidecarNaming::Full]);
            let after = at(owner_stem, other_stem);
            rename(&mut s, ids, "Keeper");
            assert_eq!(listing(&dir), after, "rename {ids:?} of {owner} + {other}");
            undo(&mut s);
            assert_eq!(listing(&dir), before, "undo rename {ids:?} of {owner} + {other}");
            redo(&mut s);
            assert_eq!(listing(&dir), after, "redo rename {ids:?} of {owner} + {other}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

/// Undo and redo move a stem sidecar as the rename did, even when the library ranks the new name's stem differently.
/// `a.jpg` owns `a.xmp` beside `a.tif` and is renamed to `b.jpg` beside the raw `b.dng`, which would own `b.xmp`: the
/// packet goes to `b.jpg.xmp`, and undo takes it back to `a.xmp`.
#[test]
fn undo_moves_the_stem_sidecar_as_the_rename_did() {
    let (dir, mut s) = library("stem-share-undo", &[&PAIR[..], &[("b.dng", "raw")]].concat(), &["a.jpg", "a.tif", "b.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    let after = listing(&dir);
    assert!(has(&dir, "b.jpg.xmp", "jpeg edits"), "{after:?}");
    assert!(!after.iter().any(|(name, _)| name == "a.xmp" || name == "b.xmp"), "{after:?}");
    for _ in 0..2 {
        undo(&mut s);
        assert_eq!(listing(&dir), before);
        redo(&mut s);
        assert_eq!(listing(&dir), after);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A packet that went under its photo's own name when the photo was renamed beside a raw stays with the photo when it is
/// renamed again (`a.jpg` → `b.jpg` beside `b.dng` → `c.jpg`), and undo takes it back step by step.
#[test]
fn a_demoted_packet_stays_with_its_photo_on_the_next_rename() {
    let (dir, mut s) = library("stem-share-demoted-twice", &[&PAIR[..], &[("b.dng", "raw")]].concat(), &["a.jpg", "a.tif", "b.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    let middle = listing(&dir);
    rename(&mut s, &[1], "c");
    assert_eq!(
        listing(&dir),
        files(&[("a.tif", "tiff"), ("a.tif.xmp", "tiff edits"), ("b.dng", "raw"), ("c.jpg", "jpeg"), ("c.jpg.xmp", "jpeg edits")])
    );
    undo(&mut s);
    assert_eq!(listing(&dir), middle);
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    redo(&mut s);
    assert_eq!(listing(&dir), middle);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A raw that leaves its stem in the same batch is no rival for a photo arriving at it: the photo's stem sidecar goes along
/// under the new stem, as it does when the raw never was there.
#[test]
fn a_raw_leaving_a_stem_is_no_rival_for_a_photo_arriving_at_it() {
    let on_disk = [("2.dng", "raw"), ("2.xmp", "raw edits"), ("a.jpg", "jpeg"), ("a.xmp", "jpeg edits")];
    let (dir, mut s) = library("stem-share-leaving-raw", &on_disk, &["2.dng", "a.jpg"]);
    let before = listing(&dir);
    rename(&mut s, &[1, 2], "{seq}");
    assert_eq!(listing(&dir), files(&[("1.dng", "raw"), ("1.xmp", "raw edits"), ("2.jpg", "jpeg"), ("2.xmp", "jpeg edits")]));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A photo alone with its stem, renamed beside a raw of the new name, gets its stem sidecar back on undo, although the
/// library now ranks it below that raw.
#[test]
fn undo_returns_a_lone_photos_stem_sidecar_from_beside_a_raw() {
    let (dir, mut s) = library("stem-share-undo-alone", &[("a.jpg", "jpeg"), ("a.xmp", "jpeg edits"), ("b.dng", "raw")], &["a.jpg", "b.dng"]);
    rename(&mut s, &[1], "b");
    assert!(has(&dir, "b.jpg.xmp", "jpeg edits"));
    undo(&mut s);
    assert!(has(&dir, "a.jpg", "jpeg") && has(&dir, "a.xmp", "jpeg edits"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A photo alone with its stem in the library, renamed beside a raw of the new name, takes its stem sidecar under its own
/// name; one that another file on disk (`a.tif`, not in the library) still shares is copied, not taken away.
#[test]
fn a_lone_photo_copies_a_stem_sidecar_a_disk_sibling_shares_when_demoted() {
    let on_disk = [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw")];
    let (dir, mut s) = library("stem-share-lone-copy", &on_disk, &["a.jpg", "b.dng"]);
    rename(&mut s, &[1], "b");
    assert_eq!(
        listing(&dir),
        files(&[("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw"), ("b.jpg", "jpeg"), ("b.jpg.xmp", "shared edits")])
    );
    undo(&mut s);
    assert!(has(&dir, "a.jpg", "jpeg") && has(&dir, "a.xmp", "shared edits"));
    assert!(!dir.join("b.jpg").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A photo alone with its stem, renamed beside a raw that has a stem sidecar, leaves that sidecar to the raw and takes its
/// own under its own name; undo takes back only the photo's.
#[test]
fn a_lone_file_with_a_stem_packet_is_demoted_beside_a_raw() {
    let on_disk = [("b.jpg", "jpeg"), ("b.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")];
    let (dir, mut s) = library("stem-share-lone-demotion", &on_disk, &["b.jpg", "c.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "c");
    assert_eq!(listing(&dir), files(&[("c.dng", "raw"), ("c.jpg", "jpeg"), ("c.jpg.xmp", "jpeg edits"), ("c.xmp", "raw edits")]));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Two renames of one photo merged into one undo step move it once, from its last name to its first; that move treats
/// the stem sidecar as the first rename did, also when a raw of the last name now ranks above it.
#[test]
fn a_merged_undo_step_moves_the_stem_sidecar_as_the_first_rename_did() {
    let (dir, mut s) = library("stem-share-merged", &[&PAIR[..], &[("c.dng", "raw")]].concat(), &["a.jpg", "a.tif", "c.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    rename(&mut s, &[1], "c");
    s.merge_undo(2, "Rename Photo");
    let after = listing(&dir);
    assert!(has(&dir, "c.jpg.xmp", "jpeg edits"), "{after:?}");
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    redo(&mut s);
    assert_eq!(listing(&dir), after);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// In a merged undo step, each photo's single move takes the decision of its own first rename, also when another photo's
/// rename in the merged steps used the same two paths.
#[test]
fn a_merged_undo_step_takes_each_photos_own_first_decision() {
    let more = [("b.jpg", "other jpeg"), ("b.dng", "raw")];
    let (dir, mut s) = library("stem-share-merged-two-photos", &[&PAIR[..], &more].concat(), &["a.jpg", "a.tif", "b.jpg", "b.dng"]);
    let before = listing(&dir);
    // photo 1: a.jpg → c.jpg (owner of a.xmp); photo 3: b.jpg → a.jpg (b.dng owns b's stem); photo 3: a.jpg → e.jpg;
    // photo 1: c.jpg → b.jpg (alone)
    for (id, template) in [(1, "c"), (3, "a"), (3, "e"), (1, "b")] {
        rename(&mut s, &[id], template);
    }
    s.merge_undo(4, "Rename Photos");
    assert!(has(&dir, "b.jpg.xmp", "jpeg edits"));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A merged undo step merged again (three renames of one photo) still moves the stem sidecar as the first rename did.
#[test]
fn a_twice_merged_undo_step_moves_the_stem_sidecar_as_the_first_rename_did() {
    let (dir, mut s) = library("stem-share-merged-twice", &[&PAIR[..], &[("d.dng", "raw")]].concat(), &["a.jpg", "a.tif", "d.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    rename(&mut s, &[1], "c");
    s.merge_undo(2, "Rename Photo");
    rename(&mut s, &[1], "d");
    s.merge_undo(2, "Rename Photo");
    assert!(has(&dir, "d.jpg.xmp", "jpeg edits"));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A merged step that brought the photo back where it was (a → b → a) decided nothing; merged again with a real move,
/// the real move's decision is the one undo uses.
#[test]
fn a_round_trip_merged_step_does_not_hide_the_later_decision() {
    let (dir, mut s) = library("stem-share-merged-round-trip", &[&PAIR[..], &[("c.dng", "raw")]].concat(), &["a.jpg", "a.tif", "c.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    rename(&mut s, &[1], "a");
    s.merge_undo(2, "Rename Photo");
    assert_eq!(listing(&dir), before);
    rename(&mut s, &[1], "c");
    s.merge_undo(2, "Rename Photo");
    // c.dng owns the stem sidecar of c: the packet goes under the JPEG's own name
    assert!(has(&dir, "c.jpg.xmp", "jpeg edits"));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Two renames merged into one undo step, the first an owner's plain move and the second a demotion beside a raw, undo as
/// the demotion did: the raw's own `c.xmp` stays.
#[test]
fn a_merged_undo_step_keeps_a_later_demotion() {
    let on_disk = [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("b.tif", "tiff b"), ("a.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")];
    let (dir, mut s) = library("stem-share-merged-demotion", &on_disk, &["a.jpg", "a.tif", "b.tif", "c.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    rename(&mut s, &[1], "c");
    s.merge_undo(2, "Rename Photo");
    let after = listing(&dir);
    assert!(has(&dir, "c.jpg.xmp", "jpeg edits"), "{after:?}");
    assert!(has(&dir, "c.xmp", "raw edits"), "{after:?}");
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    redo(&mut s);
    assert_eq!(listing(&dir), after);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Two renames merged into one undo step, the first an owner's move of its own `<file>.xmp` and the second beside a raw
/// with no stem sidecar to demote, undo as the steps did: the raw keeps its `c.xmp`.
#[test]
fn a_merged_undo_step_keeps_a_later_sibling_step() {
    let on_disk = [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.jpg.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")];
    let (dir, mut s) = library("stem-share-merged-sibling", &on_disk, &["a.jpg", "a.tif", "c.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    rename(&mut s, &[1], "c");
    s.merge_undo(2, "Rename Photo");
    assert!(has(&dir, "c.xmp", "raw edits"));
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A demoted file that has a stem sidecar and its own `<file>.xmp` would send both to one name: the move is refused, and
/// nothing is moved or reported as done.
#[test]
fn a_demotion_with_two_packets_is_refused_before_anything_moves() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Jpeg"), ("/p/a.tif", "Tiff"), ("/p/a.xmp", "stem packet"), ("/p/a.jpg.xmp", "own packet")]);
    let before = fs.listing();
    let error = move_file_shared(&fs, "/p/a.jpg", "/p/b.jpg", StemShare::Demoted).unwrap_err();
    assert!(!error.moved);
    assert_eq!(fs.listing(), before);
}

/// A file demoted to a name without an extension would put its packet at `b.xmp`, the stem sidecar of the file that owns
/// that stem: the move is refused before anything moves.
#[test]
fn a_demotion_to_an_extensionless_name_is_refused() {
    let fs = FakeFs::new(false, &[("/p/a", "Image"), ("/p/a.xmp", "packet"), ("/p/b.dng", "Raw")]);
    let before = fs.listing();
    let error = move_file_shared(&fs, "/p/a", "/p/b", StemShare::Demoted).unwrap_err();
    assert!(!error.moved);
    assert_eq!(fs.listing(), before);
}

/// The stem sidecar of a file without an extension and its own sidecar are one path, and on a case-insensitive volume its
/// packet answers to `a.XMP` and `a.xmp`: that is one packet, not two colliding ones, and a demotion takes it along once.
#[test]
fn a_demotion_with_one_packet_in_two_spellings_goes_ahead() {
    let fs = FakeFs::new(true, &[("/p/a", "Image"), ("/p/a.XMP", "packet")]);
    move_file_shared(&fs, "/p/a", "/p/b.jpg", StemShare::Demoted).unwrap();
    assert_eq!(fs.listing(), files(&[("/p/b.jpg", "Image"), ("/p/b.jpg.XMP", "packet")]));
}

/// Undo of a demotion puts back only a packet the rename took from the stem name: a photo whose only packet is its own
/// `<file>.xmp` keeps it under that name through rename and undo, and no `a.xmp` appears for the other file of the stem
/// to read.
#[test]
fn undo_leaves_an_own_packet_under_its_own_name() {
    let on_disk = [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.jpg.xmp", "jpeg edits"), ("b.dng", "raw")];
    let (dir, mut s) = library("stem-share-own-packet", &on_disk, &["a.jpg", "a.tif", "b.dng"]);
    let before = listing(&dir);
    rename(&mut s, &[1], "b");
    let after = listing(&dir);
    assert!(has(&dir, "b.jpg.xmp", "jpeg edits"), "{after:?}");
    undo(&mut s);
    assert_eq!(listing(&dir), before);
    redo(&mut s);
    assert_eq!(listing(&dir), after);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Each move of a batch keeps its own stem share, also when its destination is the source of another move
/// (`a.jpg` → `c.jpg`, then `b.jpg` → `a.jpg`).
#[test]
fn a_move_into_another_moves_source_keeps_its_own_stem_share() {
    let fs = FakeFs::new(
        false,
        &[("/p/a.jpg", "A"), ("/p/a.tif", "T"), ("/p/a.xmp", "A edits"), ("/p/b.jpg", "B"), ("/p/b.dng", "R"), ("/p/b.xmp", "R edits")],
    );
    let moves = [("/p/a.jpg", "/p/c.jpg", StemShare::Owner), ("/p/b.jpg", "/p/a.jpg", StemShare::Sibling)];
    let shares: StemShares = moves.iter().map(|(a, b, share)| (share_key(a, b), *share)).collect();
    let moves = moves.map(|(a, b, _)| (a.to_string(), b.to_string()));
    move_all(&fs, &moves, &shares).unwrap();
    assert_eq!(
        fs.listing(),
        files(&[("/p/a.jpg", "B"), ("/p/a.tif", "T"), ("/p/b.dng", "R"), ("/p/b.xmp", "R edits"), ("/p/c.jpg", "A"), ("/p/c.xmp", "A edits"),])
    );
}
