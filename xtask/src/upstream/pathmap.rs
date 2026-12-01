//! docs/upstream-paths.toml: where each upstream path lands in our tree, or why it does not.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::{by_key, is_full_sha};

pub const PATH_MAP: &str = "docs/upstream-paths.toml";

/// One upstream's table in docs/upstream-paths.toml (its header comment explains the entries).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathMap {
    #[serde(default)]
    pub(super) map: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) moved: BTreeMap<String, Moved>,
    #[serde(default)]
    lineage: BTreeMap<String, Lineage>,
    #[serde(default)]
    shared: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) unmapped: BTreeMap<String, String>,
    #[serde(default)]
    never: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) skip: Vec<String>,
    pub(super) auto: Option<Auto>,
}

/// Whether the rule `prefix` covers `path`: "dir/" covers everything below it, "file" only itself.
fn covers(prefix: &str, path: &str) -> bool {
    path == prefix || (prefix.ends_with('/') && path.starts_with(prefix))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Moved {
    pub(super) ours: String,
    pub(super) to: String,
    pub(super) at: String,
}

/// The upstream moved files out of `from` into a directory of its own, from commit `since` on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lineage {
    from: String,
    since: String,
}

/// What happens to an upstream path.
#[derive(Debug, PartialEq)]
pub(crate) enum Route {
    To(String),
    /// Placed only by following the file's upstream renames back to a file of ours. A new file
    /// goes here, where its path under `from` maps, if we have the directory.
    Lineage(String),
    Skip,
    /// Part of a feature we never took; why.
    NotTaken(String),
    Refuse(String),
}

enum Rule<'a> {
    Map(&'a str),
    Moved(&'a Moved),
    Lineage(&'a Lineage),
    Unmapped(&'a str),
    Never(&'a str),
    Skip,
}

impl PathMap {
    fn rules(&self) -> impl Iterator<Item = (&str, Rule<'_>)> {
        let map = self.map.iter().chain(&self.shared).map(|(p, ours)| (p.as_str(), Rule::Map(ours)));
        let moved = self.moved.iter().map(|(p, m)| (p.as_str(), Rule::Moved(m)));
        let lineage = self.lineage.iter().map(|(p, l)| (p.as_str(), Rule::Lineage(l)));
        let unmapped = self.unmapped.iter().map(|(p, why)| (p.as_str(), Rule::Unmapped(why)));
        let never = self.never.iter().map(|(p, why)| (p.as_str(), Rule::Never(why)));
        map.chain(moved).chain(lineage).chain(unmapped).chain(never).chain(self.skip.iter().map(|p| (p.as_str(), Rule::Skip)))
    }

    /// The longest prefix rule for `path`. `moved_since(at)` says whether the commit being ported
    /// is `at` or a descendant of it (`at` of a `moved` entry, `since` of a `lineage` one).
    pub(crate) fn route(&self, path: &str, moved_since: &dyn Fn(&str) -> Result<bool>) -> Result<Route> {
        let best = self.rules().filter(|(p, _)| covers(p, path)).max_by_key(|(p, _)| p.len());
        Ok(match best {
            None => Route::Refuse(format!("not in {PATH_MAP}; add it there")),
            Some((p, Rule::Map(ours))) => Route::To(format!("{ours}{}", &path[p.len()..])),
            Some((p, Rule::Moved(m))) => {
                if moved_since(&m.at)? {
                    Route::Refuse(format!("moved to {} in {}; port by hand into {}", m.to, m.at, m.ours))
                } else {
                    Route::To(format!("{}{}", m.ours, &path[p.len()..]))
                }
            }
            Some((p, Rule::Lineage(l))) => {
                let earlier = format!("{}{}", l.from, &path[p.len()..]);
                if !moved_since(&l.since)? {
                    Route::Refuse(format!("upstream moved {} to {p} only in {}, which this commit does not descend from", l.from, l.since))
                } else if let Route::To(ours) = self.route(&earlier, moved_since)? {
                    Route::Lineage(ours)
                } else {
                    Route::Refuse(format!("{p} follows {}, and {PATH_MAP} cannot place {earlier}", l.from))
                }
            }
            Some((_, Rule::Unmapped(why))) => Route::Refuse(why.to_string()),
            Some((_, Rule::Never(why))) => Route::NotTaken(why.to_string()),
            Some((_, Rule::Skip)) => Route::Skip,
        })
    }
}

/// `[<upstream>.auto]`: the commits `auto-port` does not try, decided before placing any path.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Auto {
    /// A commit whose subject contains one of these is skipped.
    #[serde(default)]
    skip_subjects: Vec<String>,
    /// A commit that touches a path under one of these needs help.
    #[serde(default)]
    hold_paths: Vec<String>,
    /// A commit over either size needs help.
    max_files: usize,
    max_lines: usize,
    #[cfg_attr(not(test), expect(dead_code, reason = "auto-port reads it once it is implemented"))]
    pub(super) gap: Gap,
}

/// What `auto-port` does with a commit that changes a function an earlier commit it did not keep
/// also changed.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Gap {
    /// Needs help, as the earlier change may be what makes it right.
    Block,
    /// Tried, and named in the report if kept.
    Flag,
}

/// Why `auto-port` does not try a commit.
#[derive(Debug, PartialEq)]
pub(crate) enum Screened {
    /// Skipped: the subject contains this.
    Subject(String),
    /// Needs help: the commit touches this held path.
    Held(String),
    /// Needs help: the commit is larger than the table allows.
    TooLarge { files: usize, lines: usize },
}

#[cfg_attr(not(test), expect(dead_code, reason = "auto-port calls it once it is implemented"))]
impl Auto {
    /// Whether `auto-port` leaves alone a commit with `subject` that changes `lines` lines in
    /// `paths` (upstream paths, every file of the commit).
    pub(crate) fn screen(&self, subject: &str, paths: &[&str], lines: usize) -> Option<Screened> {
        if let Some(pattern) = self.skip_subjects.iter().find(|p| subject.contains(p.as_str())) {
            return Some(Screened::Subject(pattern.clone()));
        }
        if let Some(path) = paths.iter().find(|path| self.hold_paths.iter().any(|held| covers(held, path))) {
            return Some(Screened::Held(path.to_string()));
        }
        (paths.len() > self.max_files || lines > self.max_lines).then_some(Screened::TooLarge { files: paths.len(), lines })
    }
}

/// Upstream key → its path map.
pub(crate) fn load_path_maps(root: &Path) -> Result<BTreeMap<String, PathMap>> {
    parse_path_maps(&std::fs::read_to_string(root.join(PATH_MAP)).context(PATH_MAP)?).context(PATH_MAP)
}

/// A `map` or `moved` target: our path, the upstream mapping to it, and for `moved` the upstream
/// it hands the path to.
type Target<'a> = (&'a str, &'a str, Option<&'a str>);

/// Reads the maps and refuses entries that would send two upstream directories into one of ours
/// (patches from unrelated histories would merge into the same files) or that glue a path onto a
/// target without its `/`. Two exceptions name their files on purpose: a `shared` file, and a
/// `moved` directory's target mapped again by the upstream it moved to (the first word of `to`),
/// which takes over its fixes from `at` on.
fn parse_path_maps(text: &str) -> Result<BTreeMap<String, PathMap>> {
    let maps: BTreeMap<String, PathMap> = toml::from_str(text)?;
    let mut targets: Vec<Target> = Vec::new();
    for (key, map) in &maps {
        if by_key(key).is_none() {
            bail!("unknown upstream `{key}`");
        }
        let mut prefixes: Vec<&str> = map.rules().map(|(p, _)| p).collect();
        prefixes.sort_unstable();
        if let Some(w) = prefixes.windows(2).find(|w| w[0] == w[1]) {
            bail!("[{key}] lists `{}` twice", w[0]);
        }
        let moved = map.moved.iter().map(|(p, m)| (p, &m.ours, m.to.split_whitespace().next()));
        for (from, ours, handed_to) in map.map.iter().map(|(p, ours)| (p, ours, None)).chain(moved) {
            if from.ends_with('/') != ours.ends_with('/') {
                bail!("[{key}] `{from}` and `{ours}` must both end with `/` or neither");
            }
            targets.push((ours, key, handed_to));
        }
        if let Some((from, ours)) = map.shared.iter().find(|(from, ours)| from.ends_with('/') || ours.ends_with('/')) {
            bail!("[{key}.shared] `{from}` and `{ours}` must both be files");
        }
        for (prefix, Lineage { from, since }) in &map.lineage {
            if !prefix.ends_with('/') || !from.ends_with('/') {
                bail!("[{key}.lineage] `{prefix}` and its `from` must both end with `/`");
            }
            if !map.map.keys().any(|p| p.ends_with('/') && from.starts_with(p.as_str())) {
                bail!("[{key}.lineage] `{prefix}`: `from` {from} is not under a [{key}.map] directory");
            }
            // `from` is routed again, so it must not lead back into a lineage directory.
            if let Some(other) = map.lineage.keys().find(|p| from.starts_with(p.as_str()) || p.starts_with(from.as_str())) {
                bail!("[{key}.lineage] `{prefix}`: `from` {from} overlaps the lineage directory {other}");
            }
            if !is_full_sha(since) {
                bail!("[{key}.lineage] `{prefix}`: `since` must be a full commit hash");
            }
        }
        if let Some(auto) = &map.auto
            && auto.skip_subjects.iter().any(String::is_empty)
        {
            bail!("[{key}.auto] an empty `skip_subjects` entry would skip every commit");
        }
    }
    targets.sort_unstable();
    let handover = |a: &Target, b: &Target| a.0 == b.0 && a.2 == Some(b.1) && b.2.is_none();
    let overlap = |a: &Target, b: &Target| (a.0 == b.0 || (a.0.ends_with('/') && b.0.starts_with(a.0))) && !handover(a, b) && !handover(b, a);
    if let Some(w) = targets.windows(2).find(|w| overlap(&w[0], &w[1])) {
        bail!("`{}` and `{}` overlap: two upstream paths would land in the same files of ours", w[0].0, w[1].0);
    }
    Ok(maps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_map_resolves_longest_prefix() -> Result<()> {
        let map: PathMap = toml::from_str(
            r#"
skip = ["docs/"]
[map]
"crates/" = "ours/"
"crates/algo/" = "crates/pc-algo/"
[moved]
"crates/cms/" = { ours = "crates/pc-cms/", to = "craft-libs craft-cms", at = "abc1234" }
[unmapped]
"crates/algo/vendor/" = "vendored"
"Cargo.toml" = "workspace dependencies"
"#,
        )?;
        let before = |at: &str| -> Result<bool> {
            assert_eq!(at, "abc1234");
            Ok(false)
        };
        let after = |_: &str| -> Result<bool> { Ok(true) };
        let route = |path: &str| map.route(path, &before).unwrap();
        assert_eq!(route("crates/algo/src/blur.rs"), Route::To("crates/pc-algo/src/blur.rs".into()));
        assert_eq!(route("crates/other/a.rs"), Route::To("ours/other/a.rs".into()));
        assert_eq!(route("crates/algo/vendor/x.c"), Route::Refuse("vendored".into()));
        assert_eq!(route("Cargo.toml"), Route::Refuse("workspace dependencies".into()));
        assert_eq!(route("docs/a.md"), Route::Skip);
        assert_eq!(route("Cargo.toml.orig"), Route::Refuse(format!("not in {PATH_MAP}; add it there")));
        assert_eq!(route("crates/cms/src/a.rs"), Route::To("crates/pc-cms/src/a.rs".into()));
        assert_eq!(
            map.route("crates/cms/src/a.rs", &after)?,
            Route::Refuse("moved to craft-libs craft-cms in abc1234; port by hand into crates/pc-cms/".into())
        );
        Ok(())
    }

    #[test]
    fn lineage_routes_through_its_from_directory_and_never_says_why() -> Result<()> {
        let map: PathMap = toml::from_str(
            r#"
[map]
"crates/engine/" = "crates/pc-engine/"
[lineage]
"crates/engine-core/" = { from = "crates/engine/", since = "abc1234" }
[never]
"crates/engine/src/hdr.rs" = "HDR toning not taken"
"#,
        )?;
        let after = |_: &str| -> Result<bool> { Ok(true) };
        let before = |_: &str| -> Result<bool> { Ok(false) };
        assert_eq!(map.route("crates/engine-core/src/a.rs", &after)?, Route::Lineage("crates/pc-engine/src/a.rs".into()));
        assert_eq!(
            map.route("crates/engine-core/src/a.rs", &before)?,
            Route::Refuse("upstream moved crates/engine/ to crates/engine-core/ only in abc1234, which this commit does not descend from".into())
        );
        assert_eq!(map.route("crates/engine/src/hdr.rs", &after)?, Route::NotTaken("HDR toning not taken".into()));
        Ok(())
    }

    #[test]
    fn lineage_entries_must_follow_a_mapped_directory() {
        let sha = "b69ad02ccc4ed27914908e0b8cb0daac1908dd4f";
        let parse =
            |lineage: &str| parse_path_maps(&format!("[photocraft.map]\n\"crates/engine/\" = \"crates/pc-engine/\"\n[photocraft.lineage]\n{lineage}\n"));
        let err = |lineage: &str| format!("{:#}", parse(lineage).unwrap_err());
        assert!(parse(&format!("\"crates/engine-core/\" = {{ from = \"crates/engine/\", since = \"{sha}\" }}")).is_ok());
        assert!(err(&format!("\"crates/core/\" = {{ from = \"crates/other/\", since = \"{sha}\" }}")).contains("not under a [photocraft.map] directory"));
        assert!(
            err(&format!("\"crates/engine/x/\" = {{ from = \"crates/engine/\", since = \"{sha}\" }}"))
                .contains("overlaps the lineage directory crates/engine/x/")
        );
        assert!(err("\"crates/core/\" = { from = \"crates/engine/\", since = \"b69ad02cc\" }").contains("full commit hash"));
    }

    #[test]
    fn shared_files_and_handed_over_directories_may_share_a_target() -> Result<()> {
        let maps = parse_path_maps(
            r#"
[photocraft.shared]
"crates/color/src/cct.rs" = "crates/li-color/src/cct.rs"
[lightcraft.shared]
"crates/color/src/cct.rs" = "crates/li-color/src/cct.rs"
[lightcraft.unmapped]
"crates/color/" = "merged into li-color"
[photocraft.moved]
"crates/codecs/" = { ours = "crates/pc-codecs/", to = "craft-libs craft-image-codecs", at = "abc1234" }
[craft-libs.map]
"crates/image-codecs/" = "crates/pc-codecs/"
"#,
        )?;
        let after = |_: &str| -> Result<bool> { Ok(true) };
        assert_eq!(maps["lightcraft"].route("crates/color/src/cct.rs", &after)?, Route::To("crates/li-color/src/cct.rs".into()));
        assert_eq!(maps["lightcraft"].route("crates/color/src/spline.rs", &after)?, Route::Refuse("merged into li-color".into()));
        let err = |toml: &str| format!("{:#}", parse_path_maps(toml).unwrap_err());
        let taken = "[photocraft.moved]\n\"crates/codecs/\" = { ours = \"crates/pc-codecs/\", to = \"craft-libs\", at = \"abc1234\" }\n\
                     [lightcraft.map]\n\"crates/codecs/\" = \"crates/pc-codecs/\"\n";
        assert!(err(taken).contains("`crates/pc-codecs/` and `crates/pc-codecs/` overlap"));
        assert!(err("[lightcraft.shared]\n\"crates/color/\" = \"crates/li-color/\"\n").contains("must both be files"));
        Ok(())
    }

    #[test]
    fn auto_table_screens_subjects_held_paths_and_size() -> Result<()> {
        let maps = parse_path_maps(
            r#"
[photocraft.auto]
skip_subjects = ["Release: "]
hold_paths = ["apps/photocraft/"]
max_files = 2
max_lines = 10
gap = "block"
"#,
        )?;
        let auto = maps["photocraft"].auto.as_ref().unwrap();
        assert_eq!(auto.gap, Gap::Block);
        assert_eq!(auto.screen("Release: bump to 0.22.0", &["Cargo.toml"], 2), Some(Screened::Subject("Release: ".into())));
        assert_eq!(auto.screen("fix: menu", &["crates/ui/a.rs", "apps/photocraft/src/main.rs"], 2), Some(Screened::Held("apps/photocraft/src/main.rs".into())));
        assert_eq!(auto.screen("fix: three files", &["a.rs", "b.rs", "c.rs"], 3), Some(Screened::TooLarge { files: 3, lines: 3 }));
        assert_eq!(auto.screen("fix: long", &["a.rs"], 11), Some(Screened::TooLarge { files: 1, lines: 11 }));
        assert_eq!(auto.screen("fix: blur", &["a.rs", "b.rs"], 10), None);
        let err = |toml: &str| format!("{:#}", parse_path_maps(toml).unwrap_err());
        assert!(err("[photocraft.auto]\nskip_subjects = [\"\"]\nmax_files = 1\nmax_lines = 1\ngap = \"block\"\n").contains("would skip every commit"));
        assert!(err("[photocraft.auto]\nmax_files = 1\nmax_lines = 1\ngap = \"maybe\"\n").contains("unknown variant `maybe`"));
        Ok(())
    }

    #[test]
    fn committed_path_map_targets_exist() -> Result<()> {
        let root = crate::root();
        let maps = load_path_maps(&root)?;
        assert_eq!(maps.keys().map(String::as_str).collect::<Vec<_>>(), ["craft-libs", "lightcraft", "photocraft", "vectorcraft"]);
        for (key, map) in &maps {
            for ours in map.map.values().chain(map.moved.values().map(|m| &m.ours)) {
                assert!(root.join(ours).is_dir(), "{PATH_MAP} [{key}]: {ours} does not exist");
            }
            for ours in map.shared.values() {
                assert!(root.join(ours).is_file(), "{PATH_MAP} [{key}.shared]: {ours} does not exist");
            }
        }
        Ok(())
    }

    /// Three commits the map refused when PhotoCraft split its engine and LightCraft's color crate
    /// was merged into li-color now place every path; what rename following and the merge make of
    /// them needs the clones.
    #[test]
    fn committed_path_map_places_the_sample_commits() -> Result<()> {
        let maps = load_path_maps(&crate::root())?;
        // Each sample commit descends from every `at` and `since` it meets.
        let after = |_: &str| -> Result<bool> { Ok(true) };
        let to = |ours: &str| Route::To(ours.to_string());
        let samples = [
            ("photocraft", "1cbd6afd3b1a", "crates/engine-core/src/cmd/extra_cmds.rs", Route::Lineage("crates/pc-engine/src/cmd/extra_cmds.rs".into())),
            ("photocraft", "1cbd6afd3b1a", "crates/engine/tests/it/main.rs", to("crates/pc-engine/tests/it/main.rs")),
            ("photocraft", "1cbd6afd3b1a", "crates/engine/tests/it/ungroup_selection.rs", to("crates/pc-engine/tests/it/ungroup_selection.rs")),
            ("photocraft", "f5ee04545a00", "crates/engine-vector/src/cmd/align_cmds.rs", Route::Lineage("crates/pc-engine/src/cmd/align_cmds.rs".into())),
            ("photocraft", "f5ee04545a00", "crates/engine/tests/it/auto_blend_layer_kinds.rs", to("crates/pc-engine/tests/it/auto_blend_layer_kinds.rs")),
            ("lightcraft", "08179b9bc3f7", "crates/color/src/cct.rs", to("crates/li-color/src/cct.rs")),
            ("lightcraft", "08179b9bc3f7", "crates/develop/src/settings.rs", to("crates/lc-develop/src/settings.rs")),
            ("lightcraft", "08179b9bc3f7", "crates/gpu/tests/it/equivalence.rs", to("crates/lc-gpu/tests/it/equivalence.rs")),
            ("lightcraft", "08179b9bc3f7", "crates/pipeline/src/light_v3.rs", to("crates/lc-pipeline/src/light_v3.rs")),
            ("lightcraft", "08179b9bc3f7", "docs/process-versions.md", Route::Skip),
        ];
        for (key, sha, path, route) in samples {
            assert_eq!(maps[key].route(path, &after)?, route, "{key} {sha} {path}");
        }
        Ok(())
    }

    #[test]
    fn path_maps_reject_targets_that_collide_or_drop_the_slash() {
        let err = |toml: &str| format!("{:#}", parse_path_maps(toml).unwrap_err());
        assert!(err("[photocraft.map]\n\"crates/raster/\" = \"crates/pc-raster\"\n").contains("must both end with `/` or neither"));
        let across = "[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n[lightcraft.map]\n\"crates/b/\" = \"crates/pc-a/\"\n";
        assert!(err(across).contains("`crates/pc-a/` and `crates/pc-a/` overlap"));
        let nested = "[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n\
                      [photocraft.moved]\n\"crates/b/\" = { ours = \"crates/pc-a/src/\", to = \"craft-libs\", at = \"abc1234\" }\n";
        assert!(err(nested).contains("`crates/pc-a/` and `crates/pc-a/src/` overlap"));
        assert!(parse_path_maps("[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n\"crates/ab/\" = \"crates/pc-ab/\"\n").is_ok());
    }
}
