//! The snapshot engine against a real Chromium.
//!
//! The unit tests in `docview/cdp.rs` hold the DevTools client to a fake
//! browser on a socket pair. These hold the engine to the real one: the
//! protocol names, the flags, the pipe, the page probe and the captures are
//! only right if a Chromium agrees.
//!
//! **No Chromium, no run — and it says so.** Each test looks for a browser the
//! way the engine does (chromium, chromium-browser, google-chrome-stable,
//! google-chrome on PATH) and, finding none, prints `SKIPPED` with the sentence
//! a person would see and returns. A machine without a browser cannot tell us
//! anything about one, and it should not turn CI red for lacking one. The
//! same goes for a browser that is there but cannot start its sandbox, which
//! is GitHub's Ubuntu 24.04 runner: AppArmor forbids the user namespaces the
//! sandbox needs, and TD never runs a browser without it.
//!
//! **Nothing started here outlives the test.** Every browser a test launches
//! is recorded with its whole process tree while it runs; at the end the
//! engine is shut down and every one of those pids must be gone, and the
//! profile directory with them. Other Chromium processes on the machine are
//! never looked at.
//!
//! The engine's source is compiled into this test directly (the binary crate
//! has no library to link), which is why nothing under `docview/` other than
//! the view itself may name `crate::` — except `crate::lang`, the language
//! pack, and `crate::sharedblocks`, which are compiled in beside it.

#![allow(dead_code)]

// The language pack, which the engine's and the notes' words are looked up
// in, and the block sharing a save does: the two `crate::` paths these files
// may name.
#[path = "../src"]
mod pack {
    pub mod lang;
    pub mod sharedblocks;
}
use pack::{lang, sharedblocks};

#[path = "../src/docview"]
mod docview {
    pub mod cdp;
    pub mod engine;
    pub mod notes;
    pub mod pref;
    pub mod snapshot;
}

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use docview::engine::{
    bands, layout_hash, png_size, ConcurSupport, EngineError, Geometry, InputAnswer, PageEngine,
    PageInput, PageLayout, PageRequest,
};
use docview::notes;
use docview::pref::Html;
use docview::snapshot::SnapshotEngine;

/// One browser at a time: each is 265–570 MiB, and the cleanup check reads
/// the process table, which a neighbour's browser would only muddy.
static SERIAL: Mutex<()> = Mutex::new(());

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/page")
        .join(name)
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("td-snapshot-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The browser the engine would use, or a printed reason there is none.
///
/// Written straight to the process's stderr rather than through `eprintln!`,
/// which the test harness captures and shows only for a failure: a skip is
/// exactly the passing test whose reason a CI log has to show.
fn chromium(test: &str) -> Option<PathBuf> {
    let say = |line: String| {
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    };
    match SnapshotEngine::locate(&Html::default(), std::env::var_os("PATH").as_deref()) {
        Ok(p) => {
            say(format!("snapshot_engine::{test}: driving {}", p.display()));
            Some(p)
        }
        Err(why) => {
            say(format!(
                "SKIPPED snapshot_engine::{test}: {} (these tests drive a real Chromium)",
                why.sentence()
            ));
            None
        }
    }
}

/// Every process under `root`, root included, from /proc.
fn tree(root: u32) -> Vec<u32> {
    let mut procs = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(after) = stat.rfind(')').map(|i| &stat[i + 2..]) else {
                continue;
            };
            let ppid = after
                .split(' ')
                .nth(1)
                .and_then(|p| p.parse::<u32>().ok())
                .unwrap_or(0);
            procs.push((pid, ppid));
        }
    }
    let mut out = vec![root];
    let mut grew = true;
    while grew {
        grew = false;
        for (pid, ppid) in &procs {
            if !out.contains(pid) && out.contains(ppid) {
                out.push(*pid);
                grew = true;
            }
        }
    }
    out
}

/// Running, as opposed to gone or a zombie waiting to be reaped.
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rfind(')').map(|i| s[i + 2..].starts_with('Z')))
        .is_some_and(|zombie| !zombie)
}

struct Rig {
    engine: SnapshotEngine,
    runtime: PathBuf,
    seen: Vec<u32>,
    profiles: Vec<PathBuf>,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl Rig {
    fn new(test: &str, pref: Html, idle: Duration) -> Option<Rig> {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let binary = chromium(test)?;
        let runtime = scratch(&format!("{test}-runtime"));
        let rig = Rig {
            engine: SnapshotEngine::with_idle(pref, binary, idle, runtime.clone()),
            runtime,
            seen: Vec::new(),
            profiles: Vec::new(),
            _serial: serial,
        };
        // A browser that is there but cannot start its sandbox — Ubuntu
        // 24.04's AppArmor forbids the user namespaces it needs, as on
        // GitHub's runners — is a machine that cannot run a browser safely,
        // and says nothing about TD. TD never launches one without its
        // sandbox, so these tests do not either: they skip, and say why.
        // Any other failure to start is a failure.
        match rig.engine.warm() {
            Ok(()) => Some(rig),
            Err(EngineError::Launch(why)) if why.contains("No usable sandbox") => {
                let said = why
                    .find("No usable sandbox")
                    .map_or(why.as_str(), |i| &why[i..]);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "SKIPPED snapshot_engine::{test}: the browser cannot start its sandbox here: {}",
                    said.chars().take(160).collect::<String>()
                );
                let _ = std::fs::remove_dir_all(&rig.runtime);
                None
            }
            Err(e) => panic!("the browser would not start: {e}"),
        }
    }

    fn record(&mut self) {
        if let Some(pid) = self.engine.browser_pid() {
            for p in tree(pid) {
                if !self.seen.contains(&p) {
                    self.seen.push(p);
                }
            }
        }
        if let Some(dir) = self.engine.profile_dir() {
            if !self.profiles.contains(&dir) {
                self.profiles.push(dir);
            }
        }
    }

    fn open(&mut self, path: &Path, g: Geometry) -> Result<PageLayout, EngineError> {
        let bytes = std::fs::read(path).unwrap();
        let out = self.engine.open(&PageRequest {
            path: path.to_path_buf(),
            geometry: g,
            expect: layout_hash(&bytes),
        });
        self.record();
        out
    }

    /// Shut down, and prove it: every pid this test saw is gone and every
    /// profile it made is removed.
    fn done(mut self) {
        self.record();
        assert!(
            !self.seen.is_empty(),
            "the test never saw a browser, so it proved nothing"
        );
        self.engine.shutdown();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut left: Vec<u32> = self.seen.clone();
        while Instant::now() < deadline {
            left.retain(|p| running(*p));
            if left.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            left.is_empty(),
            "processes this test started are still running: {left:?}"
        );
        for p in &self.profiles {
            assert!(!p.exists(), "profile {} was left behind", p.display());
        }
        let _ = std::fs::remove_dir_all(&self.runtime);
    }
}

const NARROW: Geometry = Geometry {
    css_width: 600,
    viewport_css_height: 800,
    scale: 1.6,
};

#[test]
fn svg_links_resolve_without_breaking_document_extraction() {
    let Some(mut rig) = Rig::new("svg-links", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let layout = rig
        .open(&fixture("svg-links.html"), NARROW)
        .expect("SVG href objects must not break extraction or link deserialization");
    let local: Vec<_> = layout
        .links
        .iter()
        .filter(|l| l.href == "#destination")
        .collect();
    assert_eq!(local.len(), 2, "both HTML and SVG links survive");
    let destination = layout
        .fragment_top_css("destination")
        .expect("a visible destination");
    assert!(destination > 0.0);
    for link in &local {
        assert_eq!(link.fragment_top_css, Some(destination));
        assert_eq!(
            link.resolved,
            format!("file://{}#destination", fixture("svg-links.html").display())
        );
        assert!(link.rect.is_some());
    }
    let relative = layout
        .links
        .iter()
        .find(|l| l.href == "brief.html#sec-2")
        .unwrap();
    assert_eq!(
        relative.resolved,
        format!("file://{}#sec-2", fixture("brief.html").display())
    );
    assert_eq!(relative.fragment_top_css, None);
    let external = layout
        .links
        .iter()
        .find(|l| l.href.starts_with("https:"))
        .unwrap();
    assert_eq!(external.resolved, external.href);
    assert_eq!(external.fragment_top_css, None);
    let malformed = layout
        .links
        .iter()
        .find(|l| l.href == "http://[invalid")
        .unwrap();
    assert_eq!(
        malformed.resolved, malformed.href,
        "invalid URLs keep the browser's raw fallback"
    );
    assert_eq!(malformed.fragment_top_css, None);
    let based = rig
        .open(&fixture("svg-links-base.html"), NARROW)
        .expect("a base-bearing SVG document renders");
    assert_eq!(based.links.len(), 3);
    for link in &based.links {
        let want = if link.href == "#destination" {
            "https://example.com/maps/#destination"
        } else {
            "https://example.com/maps/route.html"
        };
        assert_eq!(link.resolved, want);
        assert_eq!(
            link.fragment_top_css, None,
            "the base points away from this document"
        );
    }
    rig.done();
}

#[test]
fn a_brief_renders_to_anchors_and_tiles_in_one_pass() {
    let Some(mut rig) = Rig::new("anchors", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let brief = fixture("brief.html");
    let layout = rig.open(&brief, NARROW).expect("the fixture renders");
    #[derive(serde::Deserialize)]
    struct Want {
        nid: String,
        title: String,
        dialog: Option<String>,
    }
    let want: Vec<Want> =
        serde_json::from_str(&std::fs::read_to_string(fixture("anchors.json")).unwrap()).unwrap();
    let got: Vec<(&str, &str, Option<&str>)> = layout
        .anchors
        .iter()
        .map(|a| (a.nid.as_str(), a.title.as_str(), a.dialog.as_deref()))
        .collect();
    let expected: Vec<(&str, &str, Option<&str>)> = want
        .iter()
        .map(|w| (w.nid.as_str(), w.title.as_str(), w.dialog.as_deref()))
        .collect();
    assert_eq!(got, expected, "the page's own tagging, in document order");
    for a in &layout.anchors {
        match a.dialog {
            // Inside a closed dialog nothing is laid out: no place, not zero.
            Some(_) => assert!(
                a.rect.is_none(),
                "{} has a rect inside a closed dialog",
                a.nid
            ),
            None => {
                let r = a.rect.unwrap_or_else(|| panic!("{} has no rect", a.nid));
                assert!(r.y >= 0.0 && r.y < layout.height_css, "{}: {r:?}", a.nid);
                assert!(
                    a.button.is_some(),
                    "{}: the page's own (hidden) note button keeps its box",
                    a.nid
                );
            }
        }
    }
    assert_eq!(layout.capability.notes_islands, 1);
    assert_eq!(layout.capability.tagged, 8);
    assert_eq!(layout.notes_file.as_deref(), Some("brief.html"));
    assert_eq!(layout.dialogs, vec!["d-evidence".to_string()]);
    assert!(layout
        .openers
        .iter()
        .any(|o| o.dialog == "d-evidence" && o.rect.is_some()));
    let jump = layout
        .links
        .iter()
        .find(|l| l.href == "#sec-2")
        .expect("the fragment link");
    let sec2 = layout
        .anchors
        .iter()
        .find(|a| a.nid == "finding-anchors-hold")
        .unwrap();
    assert_eq!(
        jump.fragment_top_css,
        sec2.rect.map(|r| r.y),
        "a fragment link knows where it lands"
    );
    // A fragment arriving from another document lands in the same place a
    // link on the page itself does, and finds an <a name> as a browser does.
    assert_eq!(layout.fragment_top_css("sec-2"), jump.fragment_top_css);
    let more = layout
        .fragment_top_css("more")
        .expect("an <a name> is a place a fragment can name");
    assert!(more > 0.0 && Some(more) < jump.fragment_top_css, "{more}");
    assert_eq!(
        layout.fragment_top_css("d-evidence"),
        None,
        "a closed dialog is named, and is not a place"
    );
    assert_eq!(layout.fragment_top_css("report-notes"), None);
    assert_eq!(layout.fragment_top_css("no-such-id"), None);
    assert_eq!(layout.fragment_top_css("top"), Some(0.0));
    let back = layout
        .links
        .iter()
        .find(|l| l.href == "#top")
        .expect("the link back to the top");
    assert_eq!(
        back.fragment_top_css,
        Some(0.0),
        "#top with nothing named top is the top of the page, as in a browser"
    );
    assert!(layout
        .links
        .iter()
        .any(|l| l.href == "https://example.com/brief" && l.fragment_top_css.is_none()));

    let page = layout.page.expect("a live page");
    let height_dev = layout.geometry.height_dev(layout.height_css);
    let all = bands(height_dev);
    assert!(
        all.len() >= 3,
        "the fixture is long enough for several bands: {height_dev} rows"
    );
    for band in &all {
        let tile = rig
            .engine
            .tile(page, layout.generation, *band)
            .expect("a tile");
        assert_eq!(png_size(&tile.png), Some((tile.width_dev, tile.height_dev)));
        assert_eq!(tile.width_dev, 960, "600 CSS px at scale 1.6");
        assert_eq!(tile.height_dev, band.height_dev, "band at {}", band.top_dev);
    }
    // Pixels and anchors come from one page instance: a later generation's
    // tiles are never handed out for this layout.
    assert_eq!(
        rig.engine
            .tile(page, layout.generation + 1000, all[0])
            .err(),
        Some(EngineError::Stale)
    );
    rig.engine.close(page);

    // And every brief in the skill's shared fixtures, each laid out by its
    // own notes.js: the ids and titles the skill's check recorded in a
    // browser, a concur space exactly where the browser made one, the page's
    // NOTES_FILE, and whether the brief takes concurs at all.
    for (name, case) in shared_cases() {
        let dir = scratch(&format!("anchors-{name}"));
        let brief = dir.join("brief.html");
        std::fs::copy(case.join("brief.html"), &brief).unwrap();
        let layout = rig
            .open(&brief, NARROW)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let want = case_anchors(&case);
        let got: Vec<(String, String, bool)> = layout
            .anchors
            .iter()
            .map(|a| (a.nid.clone(), a.title.clone(), a.concur_zone.is_some()))
            .collect();
        let expected: Vec<(String, String, bool)> = want
            .iter()
            .map(|w| (w.nid.clone(), w.title.clone(), w.concurrable))
            .collect();
        assert_eq!(got, expected, "{name}: anchors, in document order");
        let expect = case_expect(&case);
        assert_eq!(
            layout.notes_file.as_deref(),
            expect["notes_file"].as_str(),
            "{name}: NOTES_FILE"
        );
        let support = match expect["concur_support"].as_str() {
            Some("supported") => ConcurSupport::Supported,
            Some("unsupported") => ConcurSupport::NotSupported,
            _ => ConcurSupport::Unknown,
        };
        assert_eq!(layout.capability.concur, support, "{name}: concurs");
        if let Some(page) = layout.page {
            rig.engine.close(page);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    rig.done();
}

// ── the notes, against the skill's shared fixtures ───────────────────────────

fn shared_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/decision-brief/notes-format")
}

/// Every case the skill's fixtures carry, sorted by name.
fn shared_cases() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(shared_fixtures().join("cases"))
        .expect("the vendored fixtures")
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    out.sort();
    assert_eq!(out.len(), 15);
    out
}

#[derive(serde::Deserialize)]
struct CaseAnchor {
    nid: String,
    title: String,
    concurrable: bool,
}

fn case_anchors(case: &Path) -> Vec<CaseAnchor> {
    serde_json::from_slice(&std::fs::read(case.join("anchors.json")).unwrap()).unwrap()
}

fn case_expect(case: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(case.join("expect.json")).unwrap()).unwrap()
}

/// A file as the disk has it: its bytes, its length and when it changed.
fn stat(path: &Path) -> (Vec<u8>, u64, std::time::SystemTime) {
    let meta = std::fs::metadata(path).unwrap();
    (
        std::fs::read(path).unwrap(),
        meta.len(),
        meta.modified().unwrap(),
    )
}

/// Opening a brief, reading its notes and closing it again writes nothing:
/// for every brief in the shared fixtures, and for every brief the skill
/// writes, the file's bytes and its modification time afterwards are the
/// ones it had before. The notes are read the way the view reads them —
/// from the bytes the render was made from — and the map built from them
/// with the page's own anchors and NOTES_FILE is, byte for byte, what the
/// brief's own copy map gave in a browser.
#[test]
fn opening_reading_and_closing_a_brief_leaves_its_bytes_alone() {
    let Some(mut rig) = Rig::new("read-only", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let mut maps = 0;
    for (name, case) in shared_cases() {
        for file in ["brief.html", "expected.html"] {
            let Ok(original) = std::fs::read(case.join(file)) else {
                continue;
            };
            let dir = scratch(&format!("read-{name}-{file}"));
            let brief = dir.join("brief.html");
            std::fs::write(&brief, &original).unwrap();
            // A second older than now, so a write in the same instant
            // could not hide behind a coarse clock.
            let old = std::time::SystemTime::now() - Duration::from_secs(60);
            std::fs::File::options()
                .write(true)
                .open(&brief)
                .unwrap()
                .set_modified(old)
                .unwrap();
            let before = stat(&brief);

            let bytes = std::fs::read(&brief).unwrap();
            let read = notes::read(&bytes);
            let layout = rig
                .open(&brief, NARROW)
                .unwrap_or_else(|e| panic!("{name} {file}: {e}"));
            if file == "expected.html" {
                let label = layout.notes_file.clone().expect("notes.js ran");
                let pairs: Vec<(&str, &str)> = layout
                    .anchors
                    .iter()
                    .map(|a| (a.nid.as_str(), a.title.as_str()))
                    .collect();
                let concurs = match layout.capability.concur {
                    ConcurSupport::Supported => read.concurs.clone().unwrap(),
                    _ => notes::ConcurMap::default(),
                };
                let notes = read.notes.clone().expect("an island").expect("readable");
                let map = notes::build_map(&label, &notes, &concurs, &pairs);
                let want = std::fs::read_to_string(case.join("expected-map.txt")).unwrap();
                assert_eq!(map, want, "{name}: the map, through the engine");
                maps += 1;
            }
            if let Some(page) = layout.page {
                // A dialog opened and closed on the way, as a reader would.
                for id in &layout.dialogs {
                    let _ = rig.engine.dialog(page, layout.generation, id);
                }
                rig.engine.close(page);
            }
            let after = stat(&brief);
            assert!(
                before == after,
                "{name} {file}: the file changed: {} bytes then {}, modified {:?} then {:?}",
                before.1,
                after.1,
                before.2,
                after.2
            );
            assert_eq!(after.0, original, "{name} {file}: not one byte moved");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    assert_eq!(maps, 11);
    rig.done();
}

/// The picture of a brief is the same whatever notes it holds: the page's
/// own notes chrome is hidden, and so is the rule it draws beside an anchor
/// with notes, because TD draws its own from the file. So a saved note moves
/// nothing in the picture and nothing in the layout, and a render stays true
/// after a save. Measured on the skill's own pair: a brief with empty
/// islands and the same brief after two notes and two concurs were written.
#[test]
fn a_briefs_notes_are_not_in_the_picture() {
    let Some(mut rig) = Rig::new("notes-picture", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let case = shared_fixtures().join("cases/current-pristine");
    let mut shots = Vec::new();
    for file in ["brief.html", "expected.html"] {
        let dir = scratch(&format!("picture-{file}"));
        let brief = dir.join("brief.html");
        std::fs::copy(case.join(file), &brief).unwrap();
        let layout = rig.open(&brief, NARROW).unwrap();
        let page = layout.page.unwrap();
        let tiles: Vec<Vec<u8>> = bands(layout.geometry.height_dev(layout.height_css))
            .into_iter()
            .map(|b| rig.engine.tile(page, layout.generation, b).unwrap().png)
            .collect();
        rig.engine.close(page);
        shots.push((layout, tiles));
        let _ = std::fs::remove_dir_all(&dir);
    }
    let ((empty, empty_tiles), (noted, noted_tiles)) = (&shots[0], &shots[1]);
    assert_eq!(empty.height_css, noted.height_css);
    let rects = |l: &PageLayout| {
        l.anchors
            .iter()
            .map(|a| (a.nid.clone(), a.rect, a.button, a.concur_zone))
            .collect::<Vec<_>>()
    };
    assert_eq!(rects(empty), rects(noted), "a saved note moved an anchor");
    assert_eq!(empty_tiles.len(), noted_tiles.len());
    for (i, (a, b)) in empty_tiles.iter().zip(noted_tiles).enumerate() {
        assert!(
            a == b,
            "band {i} differs between the brief with no notes and the brief with two ({} vs {} bytes)",
            a.len(),
            b.len()
        );
    }
    rig.done();
}

/// Bands meet with no gap and no overlap only if every capture comes back
/// exactly as many rows as it was asked for, at scales that do not divide
/// 2,048 evenly as well as at 1.6, which does.
#[test]
fn a_tile_is_exactly_the_band_it_was_asked_for_at_any_scale() {
    let Some(mut rig) = Rig::new("scales", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let g = Geometry { scale, ..NARROW };
        let layout = rig.open(&fixture("brief.html"), g).unwrap();
        let page = layout.page.unwrap();
        let all = layout.bands();
        for (i, band) in all.iter().enumerate() {
            let t = rig.engine.tile(page, layout.generation, *band).unwrap();
            assert_eq!(t.width_dev, (600.0 * scale).round() as u32, "scale {scale}");
            // The page ends on a fractional device row at some scales, and
            // Chromium stops at the last whole one: the final band may be a
            // row short, which is why the view draws a tile at the height its
            // PNG says rather than the height it asked for. Every other band
            // is exact, or two bands would overlap or gap at their seam.
            let last = i + 1 == all.len();
            let short = band.height_dev - t.height_dev;
            assert!(
                short == 0 || (last && short == 1),
                "scale {scale}, band at {}: asked {} rows, got {}",
                band.top_dev,
                band.height_dev,
                t.height_dev
            );
        }
        rig.engine.close(page);
    }
    rig.done();
}

/// The first screen is photographed while the page is still being read, as
/// the page already shows it, with no clip. It must be the very picture the
/// clipped capture takes of the same rows, at every scale a window can have,
/// or the faster first screen would be a different page.
#[test]
fn the_first_screen_taken_early_is_the_picture_a_clipped_capture_takes() {
    let Some(mut rig) = Rig::new("first-screen", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let pixels = |png: &[u8]| image::load_from_memory(png).unwrap().to_rgba8();
    for scale in [1.0f32, 1.25, 1.6, 2.0] {
        let g = Geometry { scale, ..NARROW };
        let layout = rig.open(&fixture("brief.html"), g).unwrap();
        let page = layout.page.unwrap();
        let first = layout.bands()[0];
        assert_eq!(first.top_dev, 0);
        let early = rig.engine.tile(page, layout.generation, first).unwrap();
        let clipped = rig
            .engine
            .tile_clipped(page, layout.generation, first)
            .unwrap();
        assert_eq!(
            (early.width_dev, early.height_dev),
            (clipped.width_dev, clipped.height_dev),
            "scale {scale}"
        );
        assert_eq!(early.height_dev, first.height_dev, "scale {scale}");
        let (a, b) = (pixels(&early.png), pixels(&clipped.png));
        let differ = a.pixels().zip(b.pixels()).filter(|(x, y)| x != y).count();
        assert_eq!(
            differ, 0,
            "scale {scale}: {differ} pixels differ between the early first screen and the clipped one"
        );
        rig.engine.close(page);
    }
    rig.done();
}

/// A brief's panels are photographed without the blur behind them. Three things keep theirs: a
/// page that is not a brief, a dialog, and a hover card. Sharp stripes behind each piece of
/// glass tell which is which: blurred, they come out one grey.
#[test]
fn only_a_briefs_panels_are_photographed_without_their_blur() {
    let Some(mut rig) = Rig::new("brief-blur", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("brief-blur-pages");
    let page = |name: &str, root: &str| {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "<!doctype html><style>:root {{ {root} }} \
                 body {{ margin: 0; height: 800px; background: repeating-linear-gradient(90deg, #000 0 8px, #fff 8px 16px); }} \
                 .pane, .before::before, .tip {{ position: absolute; left: 0; width: 400px; height: 100px; content: ''; }} \
                 .pane {{ top: 0; }} .before::before {{ top: 200px; }} .tip {{ top: 400px; }} .inner {{ top: 600px; backdrop-filter: none !important; }} .inner i {{ position: absolute; inset: 0; backdrop-filter: blur(20px); }} \
                 .pane, .before::before, .tip, dialog {{ backdrop-filter: blur(20px); }} \
                 dialog {{ margin: 0; left: 0; top: 0; width: 400px; height: 100px; padding: 0; border: 0; background: none; }} \
                 dialog::backdrop {{ background: none; }}</style>\
                 <section class=pane></section><div class=before></div><div class=tip></div><div class=\"tip inner\"><i></i></div><dialog id=d></dialog>"
            ),
        )
        .unwrap();
        path
    };
    // Light against dark along one row through the middle of a piece of
    // glass, well inside its edges.
    let contrast = |png: &[u8], y: u32| {
        let img = image::load_from_memory(png).unwrap().to_luma8();
        let row = (100..300).map(|x| img.get_pixel(x, y).0[0]);
        row.clone().max().unwrap() - row.min().unwrap()
    };
    let g = Geometry {
        scale: 1.0,
        ..NARROW
    };
    let mut seen = Vec::new();
    for (name, root) in [
        ("brief.html", "--glass-blur: blur(16px) saturate(1.5);"),
        ("other.html", "--another: 1;"),
    ] {
        let layout = rig.open(&page(name, root), g).unwrap();
        let id = layout.page.unwrap();
        let png = rig
            .engine
            .tile(id, layout.generation, layout.bands()[0])
            .unwrap()
            .png;
        let dialog = rig.engine.dialog(id, layout.generation, "d").unwrap().png;
        seen.push([50, 250, 450, 650].map(|y| contrast(&png, y) > 200));
        // The panel under the dialog is sharp in a brief; the dialog's own
        // blur softens it either way.
        assert!(
            contrast(&dialog, 50) < 60,
            "{name}: the dialog lost its blur"
        );
        rig.engine.close(id);
    }
    assert_eq!(
        seen,
        [[true, true, false, false], [false; 4]],
        "sharp behind the panel, its ::before, the hover card and glass inside one; a brief, then another page"
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

#[test]
fn resource_inventory_includes_css_and_missing_images_and_detects_edits() {
    let Some(mut rig) = Rig::new("resources", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("resource-files");
    let path = dir.join("page.html");
    let css = dir.join("style.css");
    std::fs::write(&css, "body { background: red }").unwrap();
    std::fs::write(
        &path,
        "<link rel='stylesheet' href='style.css'><img src='missing.png'><p>Resource test</p>",
    )
    .unwrap();
    let layout = rig.open(&path, NARROW).unwrap();
    let page = layout.page.unwrap();
    rig.engine
        .tile(page, layout.generation, layout.bands()[0])
        .unwrap();
    let dependencies = rig
        .engine
        .dependencies(page)
        .expect("a complete local inventory");
    assert!(dependencies.iter().any(|d| d.path == css));
    assert!(dependencies
        .iter()
        .any(|d| d.path == dir.join("missing.png") && d.hash.is_none()));
    assert!(dependencies.iter().all(|d| d.unchanged()));
    std::fs::write(&css, "body { background: tan }").unwrap();
    assert!(!dependencies.iter().all(|d| d.unchanged()));
    assert!(
        rig.engine.dependencies(page).is_none(),
        "resources edited during capture are not reusable"
    );
    rig.engine.close(page);
    rig.done();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn anchor_ids_do_not_depend_on_the_width() {
    let Some(mut rig) = Rig::new("widths", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let brief = fixture("brief.html");
    let wide = rig
        .open(
            &brief,
            Geometry {
                css_width: 968,
                viewport_css_height: 1400,
                scale: 1.6,
            },
        )
        .unwrap();
    let narrow = rig.open(&brief, NARROW).unwrap();
    let ids = |l: &PageLayout| l.anchors.iter().map(|a| a.nid.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&wide), ids(&narrow));
    // The rects are not width-invariant, and must not be reused across widths.
    let x = |l: &PageLayout| l.anchors[0].rect.map(|r| r.w);
    assert_ne!(
        x(&wide),
        x(&narrow),
        "the same anchor is laid out differently at each width"
    );
    rig.done();
}

#[test]
fn the_pages_own_notes_ui_is_not_in_the_picture() {
    let Some(mut rig) = Rig::new("chrome", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let with = fixture("brief.html");
    let src = std::fs::read_to_string(&with).unwrap();
    // The same page with the notebar and the note buttons taken out of the
    // markup altogether.
    let mut without = String::new();
    let mut rest = src.as_str();
    for (open, close) in [
        ("<!--NOTES-CHROME-->", "<!--/NOTES-CHROME-->"),
        ("/*NOTES-CHROME*/", "/*/NOTES-CHROME*/"),
    ] {
        let a = rest.find(open).expect("the fixture's markers");
        let b = rest.find(close).expect("the fixture's markers") + close.len();
        without.push_str(&rest[..a]);
        rest = &rest[b..];
    }
    without.push_str(rest);
    let dir = scratch("chrome");
    let bare = dir.join("brief.html");
    std::fs::write(&bare, without).unwrap();

    let a = rig.open(&with, NARROW).unwrap();
    let b = rig.open(&bare, NARROW).unwrap();
    assert_eq!(
        a.height_css, b.height_css,
        "hiding the notes UI moved nothing"
    );
    let first = bands(a.geometry.height_dev(a.height_css))[0];
    let shot_a = rig
        .engine
        .tile(a.page.unwrap(), a.generation, first)
        .unwrap();
    let shot_b = rig
        .engine
        .tile(b.page.unwrap(), b.generation, first)
        .unwrap();
    // The notebar sits over the first viewport and the buttons over every
    // card: with them drawn, these differ in thousands of bytes.
    assert!(
        shot_a.png == shot_b.png,
        "the first band differs from the same page with no notes UI ({} vs {} bytes)",
        shot_a.png.len(),
        shot_b.png.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

#[test]
fn a_briefs_confirm_does_not_hang_the_engine() {
    let Some(mut rig) = Rig::new("confirm", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("confirm");
    let page = dir.join("confirm.html");
    // notes.js's ✕ asks confirm('Delete every note in this brief?'); an
    // unanswered one blocks the page's main thread, and the load with it.
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body><p>before</p><script>\
         var ok = confirm('Delete every note in this brief?'); alert('and this');\
         var d = document.createElement('div'); d.className = 'notable';\
         d.dataset.nid = 'confirm-' + ok; d.dataset.ntitle = 'answered'; d.textContent = 'x';\
         document.body.appendChild(d);</script></body></html>",
    )
    .unwrap();
    let started = Instant::now();
    let layout = rig
        .open(&page, NARROW)
        .expect("a page that asks still renders");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(
        layout.anchors.first().map(|a| a.nid.as_str()),
        Some("confirm-false"),
        "dismissed, not accepted"
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A listener that answers every connection with a 404 and counts them.
struct Listener {
    port: u16,
    seen: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listener {
    fn start() -> Listener {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        let (seen, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let thread = {
            let (seen, stop) = (seen.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match l.accept() {
                        Ok((mut s, _)) => {
                            seen.fetch_add(1, Ordering::SeqCst);
                            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                            let mut buf = [0u8; 2048];
                            let _ = s.read(&mut buf);
                            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
            })
        };
        Listener {
            port,
            seen,
            stop,
            thread: Some(thread),
        }
    }

    fn page(&self, dir: &Path) -> PathBuf {
        let p = self.port;
        let path = dir.join(format!("net-{p}.html"));
        std::fs::write(
            &path,
            format!(
                "<!DOCTYPE html><html><head>\
                 <link rel=\"preconnect\" href=\"http://127.0.0.1:{p}\">\
                 <link rel=\"dns-prefetch\" href=\"http://localhost:{p}\">\
                 <link rel=\"stylesheet\" href=\"http://127.0.0.1:{p}/a.css\">\
                 <script async src=\"http://localhost:{p}/s.js\"></script>\
                 </head><body><img src=\"http://127.0.0.1:{p}/x.png\" alt=\"\">\
                 <script>fetch('http://127.0.0.1:{p}/f', {{ mode: 'no-cors' }}).catch(function () {{}});\
                 try {{ new WebSocket('ws://127.0.0.1:{p}/w'); }} catch (e) {{}}\
                 navigator.sendBeacon && navigator.sendBeacon('http://127.0.0.1:{p}/b', 'x');</script>\
                 </body></html>"
            ),
        )
        .unwrap();
        path
    }

    fn connections_after(&self, wait: Duration) -> usize {
        std::thread::sleep(wait);
        self.seen.load(Ordering::SeqCst)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn the_page_cannot_reach_the_network() {
    let dir = scratch("network");
    {
        let Some(mut rig) = Rig::new("network", Html::default(), Duration::from_secs(300)) else {
            return;
        };
        let listener = Listener::start();
        let page = listener.page(&dir);
        rig.open(&page, NARROW)
            .expect("the page renders, without what it asked for");
        assert_eq!(
            listener.connections_after(Duration::from_millis(1500)),
            0,
            "a page in the engine reached a listener on this machine"
        );
        rig.done();
    }
    // The control: the same page with the network allowed does reach it, so
    // the zero above is the block working and not a listener nobody could hit.
    let Some(mut rig) = Rig::new(
        "network-allowed",
        Html {
            network: Some("allowed".into()),
            ..Default::default()
        },
        Duration::from_secs(300),
    ) else {
        return;
    };
    let listener = Listener::start();
    let page = listener.page(&dir);
    let _ = rig.open(&page, NARROW);
    assert!(
        listener.connections_after(Duration::from_millis(1500)) > 0,
        "with the network allowed the page should have reached the listener"
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

#[test]
fn a_dialog_is_drawn_on_its_own_with_its_close_button_and_links() {
    let Some(mut rig) = Rig::new("dialog", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let layout = rig.open(&fixture("brief.html"), NARROW).unwrap();
    let page = layout.page.unwrap();
    let d = rig
        .engine
        .dialog(page, layout.generation, "d-evidence")
        .expect("the dialog renders");
    assert_eq!(png_size(&d.png), Some((d.width_dev, d.height_dev)));
    // 560 CSS px or 92% of the view, whichever is less, at scale 1.6.
    assert!((880..=900).contains(&d.width_dev), "{}", d.width_dev);
    assert_eq!(d.closers.len(), 1, "the dialog's own × button");
    assert!(
        d.grew_viewport,
        "the body scrolls at 800 px tall, so the viewport grew to show it all"
    );
    let inside: Vec<&str> = d.anchors.iter().map(|a| a.nid.as_str()).collect();
    assert_eq!(inside, vec!["sub-first-source", "sub-second-source"]);
    let height_css = d.height_dev as f32 / 1.6;
    for a in &d.anchors {
        let r = a.rect.expect("laid out while open");
        assert!(
            r.y >= 0.0 && r.y + r.h <= height_css + 1.0,
            "{} relative to the dialog: {r:?}",
            a.nid
        );
    }
    assert!(d
        .links
        .iter()
        .any(|l| l.href == "https://example.com/source" && l.rect.is_some()));
    // Asked for a dialog the page does not have, the engine says so.
    assert!(matches!(
        rig.engine.dialog(page, layout.generation, "d-nothing"),
        Err(EngineError::Page(_))
    ));
    // The dialog was closed again: the page's tiles are unchanged by it.
    let first = bands(layout.geometry.height_dev(layout.height_css))[0];
    assert!(rig.engine.tile(page, layout.generation, first).is_ok());
    rig.done();
}

#[test]
fn an_idle_browser_is_closed_and_its_profile_removed() {
    let Some(mut rig) = Rig::new("idle", Html::default(), Duration::from_secs(2)) else {
        return;
    };
    let brief = fixture("brief.html");
    let layout = rig.open(&brief, NARROW).unwrap();
    let pid = rig.engine.browser_pid().expect("a browser runs");
    let profile = rig.engine.profile_dir().expect("with a profile");
    assert!(profile.starts_with(&rig.runtime) && profile.is_dir());
    rig.engine.close(layout.page.unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.engine.browser_pid().is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        rig.engine.browser_pid(),
        None,
        "two idle seconds should have closed it"
    );
    let tree_gone = Instant::now() + Duration::from_secs(5);
    while running(pid) && Instant::now() < tree_gone {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!running(pid), "the browser process is gone");
    let removed = Instant::now() + Duration::from_secs(5);
    while profile.exists() && Instant::now() < removed {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!profile.exists(), "and its profile with it");
    // The next document starts a new one.
    rig.open(&brief, NARROW).unwrap();
    assert!(rig.engine.browser_pid().is_some_and(|p| p != pid));
    rig.done();
}

#[test]
fn a_file_that_changed_since_it_was_read_is_not_rendered_as_if_it_had_not() {
    let Some(mut rig) = Rig::new("changed", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let brief = fixture("brief.html");
    let stale = rig.engine.open(&PageRequest {
        path: brief.clone(),
        geometry: NARROW,
        expect: layout_hash(b"the bytes somebody read before an agent rewrote the file"),
    });
    rig.record();
    assert_eq!(stale.err(), Some(EngineError::FileChanged));
    rig.open(&brief, NARROW).expect("read fresh, it renders");
    rig.done();
}

// ── notes, written ───────────────────────────────────────────────────────────

/// A case's edits, as TD's writer takes them.
fn case_edits(case: &Path) -> Vec<notes::NoteEdit> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(case.join("edits.json")).unwrap()).unwrap();
    let s = |e: &serde_json::Value, k: &str| e[k].as_str().map(str::to_string);
    v["edits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let nid = s(e, "nid").unwrap();
            match e["op"].as_str().unwrap() {
                "add" => notes::NoteEdit::Add {
                    nid,
                    title: s(e, "title").unwrap(),
                    text: s(e, "text").unwrap(),
                    ts: s(e, "ts").unwrap(),
                },
                "delete" => notes::NoteEdit::Delete {
                    nid,
                    text: s(e, "text").unwrap(),
                    ts: s(e, "ts"),
                },
                "concur" => notes::NoteEdit::Concur {
                    nid,
                    ts: s(e, "ts").unwrap(),
                },
                _ => notes::NoteEdit::Unconcur { nid },
            }
        })
        .collect()
}

/// The anchors whose place differs between two layouts of one page by more
/// than half a CSS pixel, or that one of them lacks.
fn moved(before: &PageLayout, after: &PageLayout) -> Vec<String> {
    let close =
        |a: Option<docview::engine::RectCss>, b: Option<docview::engine::RectCss>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                (a.x - b.x).abs() <= 0.5
                    && (a.y - b.y).abs() <= 0.5
                    && (a.w - b.w).abs() <= 0.5
                    && (a.h - b.h).abs() <= 0.5
            }
            _ => false,
        };
    let mut out: Vec<String> = before
        .anchors
        .iter()
        .filter(|a| {
            !after.anchors.iter().any(|b| {
                b.nid == a.nid
                    && close(a.rect, b.rect)
                    && close(a.button, b.button)
                    && close(a.concur_zone, b.concur_zone)
            })
        })
        .map(|a| a.nid.clone())
        .collect();
    out.extend(
        after
            .anchors
            .iter()
            .filter(|b| !before.anchors.iter().any(|a| a.nid == b.nid))
            .map(|b| b.nid.clone()),
    );
    if (before.height_css - after.height_css).abs() > 0.5 {
        out.push(format!(
            "(height {} -> {})",
            before.height_css, after.height_css
        ));
    }
    out
}

/// TD writes each case's edits into a copy of its brief with the whole
/// commit — backup, temporary file, rename, bytes read back — then the
/// engine opens the written file fresh, and the brief's own notes.js shows a
/// note on exactly the anchors written and a stamp on exactly the decisions
/// concurred. And not one anchor moved: the page lays out the same with the
/// notes as without them.
#[test]
fn a_saved_note_is_read_back_as_written_and_moves_no_anchor() {
    let Some(mut rig) = Rig::new("write-back", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let mut checked = 0;
    for (name, case) in shared_cases() {
        let expect = case_expect(&case);
        if expect["refuse"].is_string() {
            continue;
        }
        let dir = scratch(&format!("write-{name}"));
        let brief = dir.join("brief.html");
        std::fs::copy(case.join("brief.html"), &brief).unwrap();
        let before = rig.open(&brief, NARROW).unwrap();
        if let Some(p) = before.page {
            rig.engine.close(p);
        }
        let bytes = std::fs::read(&brief).unwrap();
        let pairs: Vec<(&str, &str)> = before
            .anchors
            .iter()
            .map(|a| (a.nid.as_str(), a.title.as_str()))
            .collect();
        let rev = notes::iso_millis(std::time::SystemTime::now());
        let plan = notes::plan_write(
            &bytes,
            &case_edits(&case),
            &notes::WriteArgs {
                anchors: &pairs,
                label: before.notes_file.as_deref().unwrap(),
                concurs: before.capability.concur == ConcurSupport::Supported,
                rev: &rev,
                path: &brief,
            },
        )
        .unwrap_or_else(|r| panic!("{name}: {}", r.sentence()));
        notes::verify(&bytes, &plan).unwrap();
        let backups = notes::Backups {
            dir: dir.join("state/brief-backups/x"),
            keep: notes::KEEP_BACKUPS,
        };
        let written = notes::commit(&brief, &bytes, &plan, &backups).unwrap();
        assert_eq!(std::fs::read(&written.backup).unwrap(), bytes);
        let back = rig.engine.read_back(&brief, NARROW).unwrap();
        rig.record();
        notes::confirm(&plan, &back.anchors)
            .unwrap_or_else(|why| panic!("{name}: the written file shows otherwise: {why}"));
        assert_eq!(
            moved(&before, &back),
            Vec::<String>::new(),
            "{name}: a saved note moved an anchor"
        );
        assert_eq!(
            back.rendered, before.rendered,
            "{name}: the layout's hash kept"
        );
        checked += 1;
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert_eq!(checked, 11);
    rig.done();
}

/// Least-confident decision 2, measured on Parker's own briefs: a COPY of
/// every brief in the report archive gets a note on its first anchor (and a
/// stamp on its first decision, where it takes one), written by TD's whole
/// commit; the copy is read back through the engine, and every anchor is
/// compared with the render of the copy before the note. The originals are
/// only ever read.
///
/// Ignored in the ordinary run: it reads folders only this machine has.
/// `TD_ARCHIVE` names them, colon-separated; unset, the two report folders.
///
///   cargo test --test snapshot_engine -- --ignored --nocapture archive
#[test]
#[ignore]
fn a_saved_note_moves_no_anchor_across_the_report_archive() {
    let Some(mut rig) = Rig::new("archive", Html::default(), Duration::from_secs(600)) else {
        return;
    };
    let home = std::env::var("HOME").unwrap();
    let dirs = std::env::var("TD_ARCHIVE")
        .unwrap_or_else(|_| format!("{home}/Work/terminal-delight/reports:{home}/Work/reports"));
    let mut briefs: Vec<PathBuf> = dirs
        .split(':')
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|r| r.flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "html"))
        .collect();
    briefs.sort();
    let (mut measured, mut moved_in, mut skipped, mut unshown) =
        (0, Vec::new(), Vec::new(), Vec::new());
    let wide = Geometry {
        css_width: 968,
        viewport_css_height: 1400,
        scale: 1.6,
    };
    for (i, original) in briefs.iter().enumerate() {
        let before_bytes = std::fs::read(original).unwrap();
        let dir = scratch(&format!("archive-{i}"));
        // The same name, so NOTES_FILE and the storage key are the brief's own.
        let copy = dir.join(original.file_name().unwrap());
        std::fs::write(&copy, &before_bytes).unwrap();
        let before = match rig.open(&copy, wide) {
            Ok(l) => l,
            Err(e) => {
                skipped.push(format!("{}: {e}", original.display()));
                let _ = std::fs::remove_dir_all(&dir);
                continue;
            }
        };
        if let Some(p) = before.page {
            rig.engine.close(p);
        }
        let first = before.anchors.first();
        let decision = before.anchors.iter().find(|a| a.concur_zone.is_some());
        let Some(first) = first else {
            skipped.push(format!("{}: no anchors", original.display()));
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        };
        let mut edits = vec![notes::NoteEdit::Add {
            nid: first.nid.clone(),
            title: first.title.clone(),
            text: "A note written by the anchor measurement.".into(),
            ts: notes::utc_minute(std::time::SystemTime::now()),
        }];
        let supported = before.capability.concur == ConcurSupport::Supported;
        if let (true, Some(d)) = (supported, decision) {
            edits.push(notes::NoteEdit::Concur {
                nid: d.nid.clone(),
                ts: notes::utc_minute(std::time::SystemTime::now()),
            });
        }
        let pairs: Vec<(&str, &str)> = before
            .anchors
            .iter()
            .map(|a| (a.nid.as_str(), a.title.as_str()))
            .collect();
        let rev = notes::iso_millis(std::time::SystemTime::now());
        let label = before.notes_file.clone().unwrap_or_default();
        let plan = match notes::plan_write(
            &before_bytes,
            &edits,
            &notes::WriteArgs {
                anchors: &pairs,
                label: &label,
                concurs: supported,
                rev: &rev,
                path: &copy,
            },
        ) {
            Ok(p) => p,
            Err(r) => {
                skipped.push(format!("{}: refused, {}", original.display(), r.kind()));
                let _ = std::fs::remove_dir_all(&dir);
                continue;
            }
        };
        let backups = notes::Backups {
            dir: dir.join("backups"),
            keep: notes::KEEP_BACKUPS,
        };
        notes::commit(&copy, &before_bytes, &plan, &backups).unwrap();
        let back = rig.engine.read_back(&copy, wide).unwrap();
        rig.record();
        let m = moved(&before, &back);
        let shown = notes::confirm(&plan, &back.anchors);
        println!(
            "{} anchors={} moved={} read-back={}",
            original.display(),
            before.anchors.len(),
            m.len(),
            if shown.is_ok() {
                "ok".to_string()
            } else {
                format!("{shown:?}")
            }
        );
        if !m.is_empty() {
            moved_in.push(format!("{}: {m:?}", original.display()));
        }
        if let Err(why) = shown {
            unshown.push(format!("{}: {why}", original.display()));
        }
        measured += 1;
        // Never the original: its bytes are what they were.
        assert_eq!(std::fs::read(original).unwrap(), before_bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }
    println!(
        "MEASURED {measured} briefs; {} with an anchor moved; {} read back otherwise; {} not written ({} files)",
        moved_in.len(),
        unshown.len(),
        skipped.len(),
        briefs.len()
    );
    for u in &unshown {
        println!("UNSHOWN {u}");
    }
    for m in &moved_in {
        println!("MOVED {m}");
    }
    for s in &skipped {
        println!("SKIPPED {s}");
    }
    rig.done();
    assert!(
        moved_in.is_empty(),
        "a saved note moved anchors in {} briefs",
        moved_in.len()
    );
    assert!(
        unshown.is_empty(),
        "{} written briefs do not show what was written",
        unshown.len()
    );
}

/// Concur zones a brief draws in its own markup are not concur support:
/// only a notes script that makes zones reads a concurs island, so only
/// that script's brief is offered a stamp.
#[test]
fn a_concur_zone_in_the_markup_is_not_concur_support() {
    let Some(mut rig) = Rig::new("markup-zones", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("markup-zones");
    let page = dir.join("stickers.html");
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body>\
         <div class=\"notable\" data-nid=\"ask-x\" data-ntitle=\"X\">X<button class=\"concur-zone\">?</button></div>\
         <script>/* reader notes */ function tag() {}</script></body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    assert_eq!(layout.capability.tagged, 1);
    assert_eq!(layout.capability.concur, ConcurSupport::NotSupported);
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A closed drawer shows its own heading and nothing else. A drawer inside it
/// is closed with it, heading and all, though the browser still lays it out
/// and answers with a box: a note button drawn there stands over other text.
#[test]
fn a_drawer_inside_a_closed_drawer_has_no_place() {
    let Some(mut rig) = Rig::new("drawers", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("drawers");
    let page = dir.join("drawers.html");
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body>\
         <details><summary class=\"notable\" data-nid=\"outer\">outer</summary>\
           <details><summary class=\"notable\" data-nid=\"inner\">inner</summary>\
             <p class=\"notable\" data-nid=\"deep\">deep</p></details></details>\
         <details open><summary>open</summary>\
           <details><summary class=\"notable\" data-nid=\"shown\">shown</summary>x</details></details>\
         </body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let placed: Vec<(&str, bool)> = layout
        .anchors
        .iter()
        .map(|a| (a.nid.as_str(), a.rect.is_some()))
        .collect();
    assert_eq!(
        placed,
        vec![
            ("outer", true),
            ("inner", false),
            ("deep", false),
            ("shown", true)
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// Every `<video>` and `<audio>` outside a dialog is reported with its box
/// and the file it plays, resolved against the page as the browser resolves
/// it: from `src`, or from the first `<source>`. A video a script feeds names
/// no file, and says so rather than naming the page; one inside a dialog is
/// not reported, because the page under the dialog is not what a press lands
/// on there. Each `<audio>` says it is a sound, among them one that loads
/// nothing until played (`preload="none"`), as the takes page's do.
#[test]
fn a_pages_videos_are_reported_with_their_boxes_and_files() {
    let Some(mut rig) = Rig::new("videos", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("videos");
    let page = dir.join("films.html");
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body style=\"margin:0\">\
         <video src=\"out/one.mp4\" style=\"display:block;width:320px;height:180px\"></video>\
         <video style=\"display:block;width:320px;height:180px\">\
           <source src=\"two%20takes.webm\" type=\"video/webm\"></video>\
         <video id=\"fed\" style=\"display:block;width:320px;height:180px\"></video>\
         <video src=\"data:video/mp4;base64,AAAAIGZ0eXBpc29t\" style=\"display:block;width:320px;height:180px\"></video>\
         <audio controls preload=\"none\" src=\"data:audio/ogg;base64,T2dnUwAC\" style=\"display:block;width:320px;height:54px\"></audio>\
         <audio controls style=\"display:block;width:320px;height:54px\">\
           <source src=\"takes/one.mp3\" type=\"audio/mpeg\"></audio>\
         <dialog id=\"d-film\"><video src=\"hidden.mp4\"></video><audio controls src=\"hidden.mp3\"></audio></dialog>\
         </body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let videos = layout.videos.expect("this probe reports videos");
    let srcs: Vec<Option<String>> = videos.iter().map(|v| v.src.clone()).collect();
    let base = format!("file://{}", dir.display());
    assert_eq!(
        srcs,
        vec![
            Some(format!("{base}/out/one.mp4")),
            Some(format!("{base}/two%20takes.webm")),
            None,
            Some("data:video/mp4;base64,AAAAIGZ0eXBpc29t".into()),
            Some("data:audio/ogg;base64,T2dnUwAC".into()),
            Some(format!("{base}/takes/one.mp3")),
        ],
        "resolved against the page, a fed one naming nothing, a carried one \
         reported whole for TD to keep, the dialog's left out"
    );
    let sounds: Vec<bool> = videos.iter().map(|v| v.sound).collect();
    assert_eq!(
        sounds,
        vec![false, false, false, false, true, true],
        "the two <audio>s, and only they, are sounds"
    );
    let tops: Vec<f32> = videos.iter().map(|v| v.rect.expect("laid out").y).collect();
    assert_eq!(
        tops,
        vec![0.0, 180.0, 360.0, 540.0, 720.0, 774.0],
        "each where the page puts it"
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A page with a hover card, an expandable section and a button that asks
/// `confirm()`, the last two below the first screen. The card behaves like
/// data-figures' hovercard.js: it opens after the pointer rests 300 ms on its
/// mark, and shuts on scroll and when the pointer leaves.
const PRESSABLE: &str = "<!DOCTYPE html><html><head><style>\
    html { scroll-behavior: smooth } body { margin: 0; font: 16px sans-serif }\
    .tip { position: fixed; display: none; width: 220px; height: 90px; background: #345; color: #fff }\
    .tip.on { display: block }\
    </style></head><body>\
    <p style=\"height: 1500px\">top of the page <a href=\"#x\">a link</a> <button data-dlg=\"d\">a dialog</button></p>\
    <p style=\"margin-top: 0\"><span id=\"mark\" data-tip=\"what the mark is\">a mark</span></p>\
    <details id=\"more\"><summary id=\"open\">more</summary><div style=\"height: 400px\">inside</div></details>\
    <p><button id=\"ask\">ask</button> <span id=\"said\">unasked</span></p>\
    <p style=\"height: 1200px\">bottom</p>\
    <dialog id=\"d\"><button id=\"in-dialog\">in a dialog</button></dialog>\
    <div class=\"tip\" id=\"tip\"></div>\
    <script>\
    var tip = document.getElementById('tip'), wait = 0;\
    document.getElementById('ask').onclick = function () { document.getElementById('said').textContent = 'answered ' + confirm('sure?'); };\
    document.addEventListener('pointerover', function (e) {\
      clearTimeout(wait); var n = e.target.closest('[data-tip]');\
      if (!n) { tip.classList.remove('on'); return; }\
      wait = setTimeout(function () { var r = n.getBoundingClientRect(); tip.textContent = n.dataset.tip;\
        tip.style.left = r.left + 'px'; tip.style.top = (r.bottom + 6) + 'px'; tip.classList.add('on'); }, 300);\
    });\
    document.addEventListener('pointerout', function (e) { if (!e.relatedTarget) { clearTimeout(wait); tip.classList.remove('on'); } });\
    addEventListener('scroll', function () { clearTimeout(wait); tip.classList.remove('on'); }, { passive: true });\
    </script></body></html>";

/// A press or a hover the reader does not answer itself reaches the page's
/// own script (docs/plans/html-press-through). The probe reports what can be
/// pressed and hovered, leaving out what TD answers itself; a hover below
/// the first screen opens its card and comes back as a picture of it; a
/// press opens an expandable section and the page is laid out again,
/// taller; a `confirm()` is answered no rather than blocking; and none of
/// it is in the bands photographed afterwards.
#[test]
fn a_press_and_a_hover_reach_the_pages_own_script() {
    let Some(mut rig) = Rig::new("press-through", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("press-through");
    let page = dir.join("pressable.html");
    std::fs::write(&page, PRESSABLE).unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let id = layout.page.expect("a live page");
    let controls = layout
        .controls
        .clone()
        .expect("this probe reports controls");
    let hovers = layout
        .hovers
        .clone()
        .expect("this probe reports hover marks");
    assert_eq!(hovers.len(), 1, "the one mark: {hovers:?}");
    let mark = hovers[0];
    assert!(mark.y > 1500.0, "below the first band: {mark:?}");
    // The summary and the ask button; never the link, the dialog button or
    // what is inside the dialog, which TD answers itself.
    assert_eq!(controls.len(), 2, "{controls:?}");
    let summary = controls[0];
    let ask = controls[1];
    assert!(summary.y > mark.y && ask.y > summary.y, "{controls:?}");

    // The first screen, which the engine photographs as the page shows it
    // rather than by a clip: any scroll or card left on the page is in it.
    let first = layout.bands()[0];
    let before = rig.engine.tile(id, layout.generation, first).unwrap().png;

    let hover = rig
        .engine
        .input(
            id,
            layout.generation,
            PageInput::Hover {
                x: mark.x + 4.0,
                y: mark.y + mark.h / 2.0,
            },
        )
        .unwrap();
    let InputAnswer::Patch(patch) = hover else {
        panic!("the hover opened the card, so something changed: {hover:?}");
    };
    assert!(
        patch.rect.y <= mark.y && patch.rect.y + patch.rect.h >= mark.y + mark.h + 90.0,
        "the picture holds the mark and the 90 px card under it: {:?}",
        patch.rect
    );
    let (w, h) = png_size(&patch.png).expect("a PNG");
    assert!(w > 0 && h > 0);
    // The card is open and the page scrolled to it: a band asked for now is
    // still the page as it rests.
    let mid = rig.engine.tile(id, layout.generation, first).unwrap().png;
    assert!(
        before == mid,
        "a band photographed while a card is open does not show it"
    );

    let press = rig
        .engine
        .input(
            id,
            layout.generation,
            PageInput::Press {
                x: summary.x + 4.0,
                y: summary.y + summary.h / 2.0,
            },
        )
        .unwrap();
    let InputAnswer::Relaid(opened) = press else {
        panic!("the section opened, so the page changed: {press:?}");
    };
    assert!(
        opened.height_css >= layout.height_css + 390.0,
        "400 px of section opened: {} then {}",
        layout.height_css,
        opened.height_css
    );
    assert_ne!(opened.generation, layout.generation);
    assert!(matches!(
        rig.engine.tile(id, layout.generation, first),
        Err(EngineError::Stale)
    ));
    let ask_now = opened.controls.as_ref().unwrap()[1];
    assert!(ask_now.y >= ask.y + 390.0, "the button moved down with it");

    let started = Instant::now();
    let asked = rig
        .engine
        .input(
            id,
            opened.generation,
            PageInput::Press {
                x: ask_now.x + 4.0,
                y: ask_now.y + ask_now.h / 2.0,
            },
        )
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "confirm() was answered (by the DevTools client), not left open"
    );
    let InputAnswer::Relaid(answered) = asked else {
        panic!("the page wrote its answer, so it changed: {asked:?}");
    };

    // The first band is above everything pressed: photographed again, it is
    // the picture it was, with no card, no scroll and no pointer in it.
    let after = rig.engine.tile(id, answered.generation, first).unwrap().png;
    assert!(
        before == after,
        "the first band is unchanged by what happened below it"
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A control whose script takes the page to another file closes the page
/// rather than leave it showing that file: the press answers `Closed`, as a
/// page the browser lost would, and nothing more is photographed from it.
#[test]
fn a_press_that_navigates_away_closes_the_page() {
    let Some(mut rig) = Rig::new("press-away", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("press-away");
    let page = dir.join("leaves.html");
    std::fs::write(
        dir.join("elsewhere.html"),
        "<!DOCTYPE html><p>another file</p>",
    )
    .unwrap();
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body style=\"margin:0\">\
         <button id=\"go\" style=\"display:block;width:200px;height:40px\" \
           onclick=\"location.href='elsewhere.html'\">go</button></body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let id = layout.page.expect("a live page");
    let go = layout.controls.as_ref().unwrap()[0];
    let pressed = rig.engine.input(
        id,
        layout.generation,
        PageInput::Press {
            x: go.x + 4.0,
            y: go.y + 4.0,
        },
    );
    assert!(matches!(pressed, Err(EngineError::Closed)), "{pressed:?}");
    let first = layout.bands()[0];
    assert!(matches!(
        rig.engine.tile(id, layout.generation, first),
        Err(EngineError::Closed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A tick changes a property, not the markup, and a select list opens a
/// popup outside the page: both used to leave the picture as it was. A tick
/// now re-lays the page out, and a select list opens inside the page, taller,
/// and takes the option pressed in it.
#[test]
fn a_tick_and_a_select_list_answer_a_press() {
    let Some(mut rig) = Rig::new("press-form", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("press-form");
    let page = dir.join("form.html");
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><body style=\"margin:0;font:16px sans-serif\">\
         <input type=\"checkbox\" id=\"tick\" style=\"display:block;width:30px;height:30px;margin:0\">\
         <select id=\"sel\" style=\"display:block;width:200px;font:16px sans-serif;margin:0\">\
         <option>Red</option><option>Green</option><option>Blue</option></select>\
         <p id=\"below\" style=\"margin:0\">below</p></body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let id = layout.page.expect("a live page");
    let controls = layout.controls.clone().unwrap();
    assert_eq!(controls.len(), 2, "{controls:?}");
    let (tick, sel) = (controls[0], controls[1]);

    let ticked = rig
        .engine
        .input(
            id,
            layout.generation,
            PageInput::Press {
                x: tick.x + 10.0,
                y: tick.y + 10.0,
            },
        )
        .unwrap();
    let InputAnswer::Relaid(after_tick) = ticked else {
        panic!("a tick changed nothing: {ticked:?}");
    };

    let opened = rig
        .engine
        .input(
            id,
            after_tick.generation,
            PageInput::Press {
                x: sel.x + 8.0,
                y: sel.y + sel.h / 2.0,
            },
        )
        .unwrap();
    let InputAnswer::Relaid(open) = opened else {
        panic!("the select list did not open in the page: {opened:?}");
    };
    let list = open.controls.as_ref().unwrap()[1];
    assert!(
        list.h > sel.h * 2.0,
        "the list is {} px tall, closed it was {}",
        list.h,
        sel.h
    );

    // The middle of three rows is Green.
    let picked = rig
        .engine
        .input(
            id,
            open.generation,
            PageInput::Press {
                x: list.x + 8.0,
                y: list.y + list.h / 2.0,
            },
        )
        .unwrap();
    let InputAnswer::Relaid(closed) = picked else {
        panic!("picking an option changed nothing: {picked:?}");
    };
    let back = closed.controls.as_ref().unwrap()[1];
    assert!(
        (back.h - sel.h).abs() < 2.0,
        "the list folded back to {} px, not {}",
        back.h,
        sel.h
    );
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}

/// A pick is drawn from the kept page without waiting for the brief to be
/// drawn again from the saved file: the choice is shown picked, photographed
/// at once, and the page put back as it was.
#[test]
fn a_pick_is_photographed_at_once_and_the_page_put_back() {
    let Some(mut rig) = Rig::new("pick-now", Html::default(), Duration::from_secs(300)) else {
        return;
    };
    let dir = scratch("pick-now");
    let page = dir.join("choice.html");
    std::fs::write(
        &page,
        "<!DOCTYPE html><html><head><style>\
         body{margin:0;font:16px sans-serif;background:#123}\
         .option{display:inline-block;width:120px;height:60px;margin:30px;border:2px solid #456;color:#eee}\
         .option.picked{border-color:#7f7;background:#264}\
         </style></head><body><p style=\"height:120px;margin:0\">above</p>\
         <div class=\"ask choice\" data-nid=\"q-fruit\"><div class=\"options\">\
         <div class=\"option\"><h4>Apple</h4></div><div class=\"option\"><h4>Banana</h4></div>\
         </div></div></body></html>",
    )
    .unwrap();
    let layout = rig.open(&page, NARROW).unwrap();
    let id = layout.page.expect("a live page");
    let band = layout.bands()[0];
    let before = rig.engine.tile(id, layout.generation, band).unwrap().png;

    let started = std::time::Instant::now();
    let picked = rig
        .engine
        .show_pick(id, layout.generation, "q-fruit", Some("Banana"))
        .unwrap()
        .expect("the choice is on the page");
    let took = started.elapsed();
    assert!(
        picked.rect.y > 80.0 && picked.rect.y < 130.0,
        "{:?}",
        picked.rect
    );
    // Put back: straight after the pick, the band is the file's again.
    let after = rig.engine.tile(id, layout.generation, band).unwrap().png;
    assert_eq!(before, after, "the pick stayed on the page");
    // Left on the page, a pick changes the band; taken away, it is the file's again.
    rig.engine
        .set_pick(id, layout.generation, "q-fruit", Some("Banana"))
        .unwrap();
    let left = rig.engine.tile(id, layout.generation, band).unwrap().png;
    assert_ne!(before, left, "a pick left on the page did not show");
    rig.engine
        .set_pick(id, layout.generation, "q-fruit", None)
        .unwrap();
    let cleared = rig.engine.tile(id, layout.generation, band).unwrap().png;
    assert_eq!(before, cleared, "taking the pick away left it showing");
    let none = rig
        .engine
        .show_pick(id, layout.generation, "q-fruit", None)
        .unwrap()
        .expect("the choice is on the page");
    assert_ne!(picked.png, none.png, "the picked card looks like no pick");
    assert!(took < Duration::from_secs(2), "a pick took {took:?}");
    assert!(rig
        .engine
        .show_pick(id, layout.generation, "q-none", Some("Banana"))
        .unwrap()
        .is_none());
    let _ = std::fs::remove_dir_all(&dir);
    rig.done();
}
