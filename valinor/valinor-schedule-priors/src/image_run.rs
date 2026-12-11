//! The stage 5 run: the priors written as one file per curve region, each enough on its own,
//! packed in one squashfs image, and checked ("Stage 5: write and check the files" in the
//! design).
//!
//! It runs stages 2 to 4 as `fit` does ([`fit_stages`], keeping stored results), then:
//!
//! 1. The fit's grid is split by curve region ([`split`]): each region's file holds the
//!    region's curves and values and a rim of its neighbours' (see
//!    `valinor_sif::speed_profile::regional`). Each file's source says where it came from: the
//!    job, the stages' versions, the reference date, the tiles, the matcher's settings, the fit's
//!    options, the feed set ([`FeedSet`]), its own region, and the regions of its rim. The detail
//!    per feed is in the reports, not the files: over every file it would be megabytes.
//! 2. The files and the manifest are written as the image's tree, with fixed permissions
//!    (directories 0755, files 0644), so the packed image doesn't depend on the umask. Until
//!    the run ends the tree is `image.partial/`.
//! 3. **The checks**, on the tree as read back ([`read_image`], which applies to each file every
//!    check the routing server applies on load, and checks the files fit together):
//!    - (a) it reads, and the files together are the grid the fit made. If not, the run fails:
//!      nothing sensible can be written.
//!    - (b) each region's file is enough on its own ([`self_sufficiency`]).
//!    - (c) stage 4's check on held-out patterns, scored with the files as read back.
//!    - (d) with `previous`, what changed from that image ([`compare`]); flags refuse nothing.
//!
//!    The image is refused when (b) or (c) fails ([`ImageChecks`]). The manifest's source then
//!    takes the check on held-out patterns, as stage 4's file does, and the tree is read back
//!    once more.
//! 4. The reports: the fit's (`report.json`, `report.txt`, and `patterns.csv`, as `fit` writes
//!    them, but refused when the image is, whichever check refuses it), the feed report
//!    ([`crate::feed_report`]: `feeds.csv` and `regions.csv`), and the checks (`checks.json`,
//!    and `checks.txt` for reading).
//! 5. The tree is packed ([`Squashfs`]: `mksquashfs` with the flags the routing image is built
//!    with, so the same tree gives the same bytes), and the packed file is checked with
//!    `unsquashfs`. Then the tree and the packed file take the names the checks give them:
//!    `image/` and `priors.sqfs`, or `image.refused/` and `priors.refused.sqfs` when a check
//!    refuses the image.
//!
//! The run's name, the packer, and the previous image are checked first (the packer by packing
//! a small tree as a run's is packed, the previous image by reading it whole), so a run that
//! would fail for any of them fails before the stages' work.
//!
//! The files are written in the order stage 4's are, for the same reasons: an earlier run's
//! image and tree (of any name) are removed first, then the tree is written as
//! `image.partial/`, then the reports and checks, then the tree is named, and the image last,
//! under the name the checks give it. So the run's directory never holds both `priors.sqfs` and
//! `priors.refused.sqfs`, or both trees; a refused image's tree doesn't pass for a good one;
//! and a run that stops partway leaves no image at all, and no tree but `image.partial/`.
//!
//! Everything goes to `IMAGE_OUT/<name>/`. The same stored results and options always give the
//! same tree and the same image, byte for byte: nothing in them is about the run.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::info;
use valinor_sif::speed_profile::{
    self, Grid, Image, ImageManifest, MANIFEST_FILE, RegionalProblem, SpeedProfile,
    SpeedProfileError, neighbours, read_image, region_file_name, split,
};
use valinor_trace_priors::output::Written;
use valinor_trace_priors::score::predict;
use valinor_trace_report::{Cell, ClassGroup, CurveRegion};

use crate::constants::IMAGE_ZSTD_LEVEL;
use crate::error::RunError;
use crate::feed_report::{feeds_csv, regions_csv};
use crate::fit_run::{
    DESCRIPTION, FitConfig, FitError, Fitted, HoldoutCheck, check, check_name, fit_stages,
};
use crate::image_check::{
    ImageChecks, ImageFile, PreviousCheck, PreviousImage, checks_text, compare, self_sufficiency,
};
use crate::match_run::hex;
use crate::run::write_atomically;
use crate::times_run::TimesRun;

/// What a stage 5 run needs.
#[derive(Clone, Debug)]
pub struct ImageConfig {
    /// The stages' and the fit's inputs and options, as `fit` takes them; `fit.out` is where
    /// the run's directory goes.
    pub fit: FitConfig,
    /// An earlier image to compare with: its directory (holding [`MANIFEST_FILE`]), or the
    /// image packed (a `.sqfs` file).
    pub previous: Option<PathBuf>,
}

/// A failure of the run as a whole.
#[derive(Debug, Error)]
pub enum ImageRunError {
    #[error(transparent)]
    Fit(#[from] FitError),
    #[error(transparent)]
    Run(#[from] RunError),
    /// The grid can't be split by region (it has control multipliers, which the fit never
    /// writes).
    #[error("split the grid by curve region: {0}")]
    Regional(#[from] RegionalProblem),
    /// A region's file doesn't encode.
    #[error("write a region's file: {0}")]
    Profile(#[from] SpeedProfileError),
    /// The manifest doesn't encode.
    #[error("write the image's manifest: {0}")]
    Manifest(#[source] speed_profile::ImageError),
    /// The tree as written doesn't read back as an image.
    #[error("read the image back from {path}: {source}")]
    ReadBack {
        path: PathBuf,
        #[source]
        source: speed_profile::ImageError,
    },
    /// The tree reads back, but not as the grid the fit made.
    #[error("read the image back from {0}: its files together are not the grid the fit made")]
    NotTheGrid(PathBuf),
    /// The previous image can't be read.
    #[error("read the previous image {path}: {problem}")]
    Previous { path: PathBuf, problem: String },
    /// A tool can't be run, or fails.
    #[error("run {tool}: {message}")]
    Tool { tool: &'static str, message: String },
    #[error("encode the checks: {0}")]
    Encode(#[from] serde_json::Error),
}

/// The feed set an image came from: how many feeds (duplicates not counted), and the SHA-256,
/// in hex, of their contents' SHA-256s in hex, sorted, each followed by a newline.
///
/// So it names the feeds' contents, whatever their names and whatever came of them: two runs on
/// the same feeds give the same set. A feed that couldn't be read has no hash, and counts as an
/// empty one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FeedSet {
    pub feeds: usize,
    pub sha256: String,
}

impl FeedSet {
    /// The set of these feeds' hashes.
    pub fn of_hashes<'a>(feeds: impl IntoIterator<Item = &'a str>) -> Self {
        let mut feeds: Vec<&str> = feeds.into_iter().collect();
        feeds.sort_unstable();
        let mut digest = Sha256::new();
        for feed in &feeds {
            digest.update(feed.as_bytes());
            digest.update(b"\n");
        }
        Self {
            feeds: feeds.len(),
            sha256: hex(&digest.finalize()),
        }
    }

    /// The set of a run's feeds, duplicates left out.
    #[must_use]
    pub fn of(run: &TimesRun) -> Self {
        Self::of_hashes(
            run.entries
                .iter()
                .filter(|e| e.duplicate_of.is_none())
                .map(|e| e.matched.sha256.as_str()),
        )
    }
}

/// What a run made.
#[derive(Clone, Debug)]
pub struct ImageRunOutput {
    /// The image written, and whether the checks refused it.
    pub path: PathBuf,
    pub refused: bool,
    /// The image's tree, as packed.
    pub tree: PathBuf,
    pub checks: ImageChecks,
    pub written: Written,
    /// The image's size.
    pub bytes: u64,
}

/// Packs an image's tree into one file, and unpacks one: [`Squashfs`] for a run, something
/// simpler where a test needs it.
pub trait Packer {
    /// Checks the packer works, so that a run it would fail fails before any work.
    ///
    /// # Errors
    ///
    /// If it can't be run, or doesn't pack and unpack as a run needs.
    fn check_works(&self) -> Result<(), ImageRunError>;

    /// Packs the tree `dir` into `file` (any file there is replaced), and checks the packed
    /// file.
    ///
    /// # Errors
    ///
    /// If packing fails, or the packed file doesn't pass the check.
    fn pack(&self, dir: &Path, file: &Path) -> Result<(), ImageRunError>;

    /// Unpacks `file` into `dir`, which must not exist yet.
    ///
    /// # Errors
    ///
    /// If unpacking fails.
    fn unpack(&self, file: &Path, dir: &Path) -> Result<(), ImageRunError>;
}

/// The squashfs packer: `mksquashfs` and `unsquashfs` (squashfs-tools).
#[derive(Clone, Copy, Debug, Default)]
pub struct Squashfs;

/// The variable reproducible builds set their times by.
const SOURCE_DATE_EPOCH: &str = "SOURCE_DATE_EPOCH";
/// The one file of the tree [`Squashfs`] tries itself on, and its contents.
const PROBE_FILE: &str = "probe";

impl Squashfs {
    /// A tool's command. `SOURCE_DATE_EPOCH` is taken out of its environment: the image's
    /// times are set by flags, and `mksquashfs` refuses to run with both.
    fn command(tool: &'static str, args: &[&std::ffi::OsStr]) -> Command {
        let mut command = Command::new(tool);
        command.args(args).env_remove(SOURCE_DATE_EPOCH);
        command
    }

    /// Runs a tool with its output captured: an error if it can't be run or if it fails, with
    /// what it wrote to stderr.
    fn run(tool: &'static str, args: &[&std::ffi::OsStr]) -> Result<Output, ImageRunError> {
        let output = Self::command(tool, args)
            .output()
            .map_err(|error| ImageRunError::Tool {
                tool,
                message: if error.kind() == io::ErrorKind::NotFound {
                    "it isn't installed (it is in squashfs-tools)".to_owned()
                } else {
                    error.to_string()
                },
            })?;
        if !output.status.success() {
            return Err(ImageRunError::Tool {
                tool,
                message: format!(
                    "it failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
        }
        Ok(output)
    }
}

impl Packer for Squashfs {
    /// Packs a tree of one small file and unpacks it, with the flags a run uses: an old
    /// squashfs-tools (before 4.4) doesn't know them all, and would otherwise fail the run
    /// only once the stages' work is done.
    fn check_works(&self) -> Result<(), ImageRunError> {
        let tool = |error: io::Error| ImageRunError::Tool {
            tool: "mksquashfs",
            message: format!("make a directory to try it in: {error}"),
        };
        let temporary = tempfile::Builder::new()
            .prefix("valinor-schedule-priors-packer")
            .tempdir()
            .map_err(tool)?;
        let (tree, packed, unpacked) = (
            temporary.path().join("tree"),
            temporary.path().join("packed.sqfs"),
            temporary.path().join("unpacked"),
        );
        fs::create_dir(&tree).map_err(tool)?;
        fs::write(tree.join(PROBE_FILE), PROBE_FILE).map_err(tool)?;
        self.pack(&tree, &packed)?;
        self.unpack(&packed, &unpacked)?;
        match fs::read(unpacked.join(PROBE_FILE)) {
            Ok(bytes) if bytes == PROBE_FILE.as_bytes() => Ok(()),
            _ => Err(ImageRunError::Tool {
                tool: "unsquashfs",
                message: "a tree packed and unpacked isn't the tree".to_owned(),
            }),
        }
    }

    /// With the flags `data_pipeline/main.go`'s `SquashfsImage` packs the routing image with,
    /// at [`IMAGE_ZSTD_LEVEL`]: no times, no owners, no extended attributes, so the same tree
    /// gives the same bytes. Then `unsquashfs` reads the superblock and lists the files.
    fn pack(&self, dir: &Path, file: &Path) -> Result<(), ImageRunError> {
        let level = IMAGE_ZSTD_LEVEL.to_string();
        let mut args: Vec<&std::ffi::OsStr> = vec![dir.as_os_str(), file.as_os_str()];
        args.extend(
            [
                "-noappend",
                "-quiet",
                "-no-progress",
                "-comp",
                "zstd",
                "-Xcompression-level",
                level.as_str(),
                "-b",
                "131072",
                "-no-xattrs",
                "-all-root",
                "-mkfs-time",
                "0",
                "-all-time",
                "0",
            ]
            .map(std::ffi::OsStr::new),
        );
        Self::run("mksquashfs", &args)?;
        Self::run("unsquashfs", &["-s".as_ref(), file.as_os_str()])?;
        Self::run(
            "unsquashfs",
            &["-l".as_ref(), "-no-progress".as_ref(), file.as_os_str()],
        )?;
        Ok(())
    }

    fn unpack(&self, file: &Path, dir: &Path) -> Result<(), ImageRunError> {
        Self::run(
            "unsquashfs",
            &[
                "-d".as_ref(),
                dir.as_os_str(),
                "-quiet".as_ref(),
                "-no-progress".as_ref(),
                "-no-xattrs".as_ref(),
                file.as_os_str(),
            ],
        )?;
        Ok(())
    }
}

/// Reads an earlier image: a directory holding its manifest, or the image packed (unpacked
/// into a temporary directory, removed after).
///
/// # Errors
///
/// [`ImageRunError::Previous`] if it isn't there, can't be unpacked, or isn't an image that
/// passes every check.
pub fn read_previous(path: &Path, packer: &dyn Packer) -> Result<PreviousImage, ImageRunError> {
    let problem = |problem: String| ImageRunError::Previous {
        path: path.to_owned(),
        problem,
    };
    let image = if path.is_dir() {
        read_image(path).map_err(|e| problem(e.to_string()))?
    } else if path.is_file() {
        let temporary = tempfile::Builder::new()
            .prefix("valinor-schedule-priors-previous")
            .tempdir()
            .map_err(|e| problem(format!("make a directory to unpack it in: {e}")))?;
        let unpacked = temporary.path().join("image");
        packer
            .unpack(path, &unpacked)
            .map_err(|e| problem(e.to_string()))?;
        read_image(&unpacked).map_err(|e| problem(e.to_string()))?
    } else {
        return Err(problem(
            "it is neither an image's directory nor a packed image".to_owned(),
        ));
    };
    let Image {
        manifest, profile, ..
    } = image;
    let grid = profile
        .grid()
        .cloned()
        .ok_or_else(|| problem("it has no grid".to_owned()))?;
    Ok(PreviousImage {
        published: manifest.published(),
        regions: manifest.regions().iter().map(|r| r.region).collect(),
        grid,
    })
}

/// The image's tree's names in a run's directory: as passed, as refused by a check, and until
/// the run ends.
const IMAGE_DIR: &str = "image";
const REFUSED_IMAGE_DIR: &str = "image.refused";
const WRITING_DIR: &str = "image.partial";
/// The image's names in a run's directory: as passed, as refused by a check, and while it is
/// being packed.
const IMAGE_FILE: &str = "priors.sqfs";
const REFUSED_IMAGE_FILE: &str = "priors.refused.sqfs";
const PACKING_FILE: &str = "priors.sqfs.partial";

/// Removes a file, if it is there.
fn remove_file(path: &Path) -> Result<(), RunError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RunError::Remove {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Starts writing a run's directory: removes an earlier run's image (of either name, or half
/// packed) and its tree (of either name, or of a run that didn't end).
///
/// # Errors
///
/// If one is there and can't be removed.
fn start_run(dir: &Path) -> Result<(), RunError> {
    for name in [IMAGE_FILE, REFUSED_IMAGE_FILE, PACKING_FILE] {
        remove_file(&dir.join(name))?;
    }
    for name in [IMAGE_DIR, REFUSED_IMAGE_DIR, WRITING_DIR] {
        let tree = dir.join(name);
        match fs::remove_dir_all(&tree) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(RunError::Remove { path: tree, source }),
        }
    }
    Ok(())
}

/// Makes a directory of the tree, if it isn't there, and gives it the tree's permissions.
fn tree_dir(path: &Path) -> Result<(), RunError> {
    let error = |source| RunError::Write {
        path: path.to_owned(),
        source,
    };
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(e) => return Err(error(e)),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(error)
}

/// Writes a file of the tree, replacing any there, with the tree's permissions.
fn tree_file(path: &Path, bytes: &[u8]) -> Result<(), RunError> {
    let error = |source| RunError::Write {
        path: path.to_owned(),
        source,
    };
    fs::write(path, bytes).map_err(error)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).map_err(error)
}

/// An image's tree: each file's path relative to its root, and its bytes.
type Tree = Vec<(String, Vec<u8>)>;

/// Writes an image's tree into `dir` (made, with its parents, if it isn't there): each file by
/// its path relative to `dir`, every directory of the tree 0755 and every file 0644, whatever
/// the umask.
///
/// # Errors
///
/// If a directory or file can't be written.
fn write_tree(dir: &Path, files: &[(String, Vec<u8>)]) -> Result<(), RunError> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).map_err(|source| RunError::Write {
            path: parent.to_owned(),
            source,
        })?;
    }
    tree_dir(dir)?;
    for (name, bytes) in files {
        let path = dir.join(name);
        // Each directory between the tree's root and the file.
        let mut at = dir.to_owned();
        let relative = Path::new(name);
        if let Some(parents) = relative.parent() {
            for part in parents.components() {
                at.push(part);
                tree_dir(&at)?;
            }
        }
        tree_file(&path, bytes)?;
    }
    Ok(())
}

/// Finishes a run's directory: writes the reports, packs the tree (written as
/// [`WRITING_DIR`]) into the image, then gives the tree and the image the names the checks give
/// them. Returns the image's path and the tree's.
///
/// [`start_run`] removes an earlier image and tree first, so the directory never holds both
/// names of either, and a run that stops before this ends leaves no image and no tree under a
/// finished name: they are there only once the reports beside them are their own.
///
/// # Errors
///
/// If a report can't be written, or the tree can't be packed, or it or the packed file can't
/// be renamed.
fn finish_run(
    dir: &Path,
    refused: bool,
    reports: &[(&str, Vec<u8>)],
    packer: &dyn Packer,
) -> Result<(PathBuf, PathBuf), ImageRunError> {
    for (name, bytes) in reports {
        write_atomically(&dir.join(name), bytes)?;
    }
    let writing = dir.join(WRITING_DIR);
    let packing = dir.join(PACKING_FILE);
    remove_file(&packing)?;
    if let Err(error) = packer.pack(&writing, &packing) {
        // Half a file is no image.
        let _ = fs::remove_file(&packing);
        return Err(error);
    }
    let write_error = |path: &Path, source| RunError::Write {
        path: path.to_owned(),
        source,
    };
    fs::File::open(&packing)
        .and_then(|f| f.sync_all())
        .map_err(|e| write_error(&packing, e))?;
    let (tree, path) = if refused {
        (REFUSED_IMAGE_DIR, REFUSED_IMAGE_FILE)
    } else {
        (IMAGE_DIR, IMAGE_FILE)
    };
    let (tree, path) = (dir.join(tree), dir.join(path));
    fs::rename(&writing, &tree).map_err(|e| write_error(&tree, e))?;
    fs::rename(&packing, &path).map_err(|e| write_error(&path, e))?;
    Ok((path, tree))
}

/// Reads the tree back as an image, and checks its files together are `grid` (check (a) in the
/// module documentation).
///
/// # Errors
///
/// If it doesn't read, or isn't `grid`.
fn read_back(dir: &Path, grid: &Grid) -> Result<Image, ImageRunError> {
    let image = read_image(dir).map_err(|source| ImageRunError::ReadBack {
        path: dir.to_owned(),
        source,
    })?;
    if image.profile.grid() != Some(grid) {
        return Err(ImageRunError::NotTheGrid(dir.to_owned()));
    }
    Ok(image)
}

/// The neighbouring regions whose values a region's file holds.
fn rim(region: CurveRegion, file: &Grid) -> Vec<CurveRegion> {
    neighbours(region)
        .into_iter()
        .filter(|&near| ClassGroup::ALL.iter().any(|&g| file.covers(near, g)))
        .collect()
}

/// The image's files: each region's file, by its name in the tree, and how the checks list it.
///
/// # Errors
///
/// If the grid can't be split, or a file doesn't encode.
fn region_files(
    fitted: &Fitted,
    config: &FitConfig,
    feed_set: &FeedSet,
) -> Result<(Tree, Vec<ImageFile>), ImageRunError> {
    let mut tree = Vec::new();
    let mut listed = Vec::new();
    for (region, grid) in split(&fitted.grid)? {
        let rim = rim(region, &grid);
        let mut source = fitted.provenance(config);
        source.insert("feed_set".to_owned(), json!(feed_set));
        source.insert("region".to_owned(), json!(region));
        source.insert("rim".to_owned(), json!(rim));
        let json = SpeedProfile::from_grid(
            fitted.published,
            Some(DESCRIPTION.to_owned()),
            Some(source.into()),
            grid,
        )
        .to_json_pretty()?;
        listed.push(ImageFile {
            region,
            rim,
            bytes: json.len(),
        });
        tree.push((region_file_name(region), json.into_bytes()));
    }
    Ok((tree, listed))
}

/// What the fit's `report.txt` says of an image the checks refused.
const REFUSED_BY_THE_CHECKS: &str = "REFUSED by the image's checks (see checks.txt).";

/// The run's reports, by name: the fit's (as `fit` writes them, but refused when the image is),
/// the feed report, and the checks.
///
/// # Errors
///
/// If a report can't be made.
fn reports(
    fitted: &Fitted,
    config: &FitConfig,
    checks: &ImageChecks,
) -> Result<Vec<(&'static str, Vec<u8>)>, ImageRunError> {
    let dir = config.out.join(&config.name);
    let table_error = |name: &str| {
        let path = dir.join(name);
        move |source| RunError::Table { path, source }
    };
    // Stage 4's reports rest on its one file, which the image holds split by region. The
    // verdict they carry is the image's, not the held-out check's alone.
    let (file_json, _) = fitted.file(config, Some(&checks.held_out))?;
    let mut reports = fitted.reports(
        config,
        &checks.held_out,
        &file_json,
        checks.refused.then_some(REFUSED_BY_THE_CHECKS),
    )?;
    reports.push((
        "feeds.csv",
        feeds_csv(&fitted.run, &fitted.feeds, &fitted.out).map_err(table_error("feeds.csv"))?,
    ));
    reports.push((
        "regions.csv",
        regions_csv(&fitted.out).map_err(table_error("regions.csv"))?,
    ));
    reports.push((
        "checks.json",
        serde_json::to_string_pretty(checks)?.into_bytes(),
    ));
    reports.push(("checks.txt", checks_text(&config.name, checks).into_bytes()));
    Ok(reports)
}

/// Runs stages 2 to 4 (keeping stored results), and writes and checks the files by region and
/// their image (see the module documentation).
///
/// # Errors
///
/// As [`run_image_with`], with [`Squashfs`] as the packer.
pub fn run_image(config: &ImageConfig) -> Result<ImageRunOutput, ImageRunError> {
    run_image_with(config, &Squashfs)
}

/// [`run_image`] with a packer of the caller's.
///
/// # Errors
///
/// If the run's name isn't plain; if the packer can't be run; if the previous image can't be
/// read; as stages 2 to 4; if the tree doesn't read back as the grid the fit made; if a file,
/// report, or the image can't be written.
pub fn run_image_with(
    config: &ImageConfig,
    packer: &dyn Packer,
) -> Result<ImageRunOutput, ImageRunError> {
    let fit_config = &config.fit;
    check_name(&fit_config.name)?;
    packer.check_works()?;
    let previous = config
        .previous
        .as_deref()
        .map(|path| read_previous(path, packer))
        .transpose()?;
    let fitted = fit_stages(fit_config)?;
    let dir = fit_config.out.join(&fit_config.name);
    let tree_root = dir.join(WRITING_DIR);

    // 1. The files by region, and the manifest.
    let feed_set = FeedSet::of(&fitted.run);
    let (mut tree, files) = region_files(&fitted, fit_config, &feed_set)?;
    let manifest = |held_out: Option<&HoldoutCheck>| {
        let mut source = fitted.provenance(fit_config);
        source.insert("feed_set".to_owned(), json!(feed_set));
        source.insert("written".to_owned(), json!(fitted.written));
        source.insert("held_out_check".to_owned(), json!(held_out));
        ImageManifest::new(
            fitted.published,
            Some(DESCRIPTION.to_owned()),
            Some(source.into()),
            files.iter().map(|f| f.region),
        )
        .to_json_pretty()
        .map_err(ImageRunError::Manifest)
    };
    tree.push((MANIFEST_FILE.to_owned(), manifest(None)?.into_bytes()));

    // 2. The tree, after an earlier run's image and tree are gone.
    start_run(&dir)?;
    write_tree(&tree_root, &tree)?;
    info!(
        regions = files.len(),
        with_rim = files.iter().filter(|f| !f.rim.is_empty()).count(),
        tree = %tree_root.display(),
        "written"
    );

    // 3. The checks, on the tree as read back.
    let image = read_back(&tree_root, &fitted.grid)?;
    let self_check = self_sufficiency(&image.files, &image.profile);
    let held_out = check(&fitted.out, |c, hour| {
        predict(
            &image.profile,
            Cell::District(c.tile, c.district),
            c.class,
            hour,
        )
    });
    // The files as read back are the fitted grid: `read_back` checked.
    let previous = previous.map_or(PreviousCheck::NotGiven, |p| {
        let regions: Vec<CurveRegion> = image.files.keys().copied().collect();
        PreviousCheck::Compared(compare(&p, &regions, &fitted.grid))
    });
    drop(image);
    tree_file(
        &tree_root.join(MANIFEST_FILE),
        manifest(Some(&held_out))?.as_bytes(),
    )?;
    read_back(&tree_root, &fitted.grid)?;
    let checks = ImageChecks::new(
        fitted.published,
        feed_set,
        files,
        self_check,
        held_out,
        previous,
    );
    info!(
        refused = checks.refused,
        speeds_compared = checks.self_sufficiency.compared,
        speeds_differing = checks.self_sufficiency.mismatches,
        "checked"
    );

    // 4. The reports.
    let reports = reports(&fitted, fit_config, &checks)?;

    // 5. The image, last.
    let (path, tree) = finish_run(&dir, checks.refused, &reports, packer)?;
    let bytes = fs::metadata(&path)
        .map_err(|source| RunError::Write {
            path: path.clone(),
            source,
        })?
        .len();
    Ok(ImageRunOutput {
        path,
        refused: checks.refused,
        tree,
        checks,
        written: fitted.written,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A packer that packs a tree as its manifest's bytes, and can be made to fail.
    struct Fake {
        fails: bool,
    }

    impl Packer for Fake {
        fn check_works(&self) -> Result<(), ImageRunError> {
            Ok(())
        }

        fn pack(&self, dir: &Path, file: &Path) -> Result<(), ImageRunError> {
            // Half a file, then the failure, as a full disk would leave it.
            let bytes = fs::read(dir.join(MANIFEST_FILE)).expect("a manifest");
            fs::write(file, &bytes[..bytes.len() / 2]).expect("written");
            if self.fails {
                return Err(ImageRunError::Tool {
                    tool: "fake",
                    message: "it failed".to_owned(),
                });
            }
            fs::write(file, bytes).expect("written");
            Ok(())
        }

        fn unpack(&self, _: &Path, _: &Path) -> Result<(), ImageRunError> {
            Err(ImageRunError::Tool {
                tool: "fake",
                message: "it doesn't unpack".to_owned(),
            })
        }
    }

    const PASSES: Fake = Fake { fails: false };

    /// One run's writes into a directory, with a manifest saying which run it is.
    fn write(
        dir: &Path,
        refused: bool,
        run: &str,
        reports: &[(&str, Vec<u8>)],
        packer: &Fake,
    ) -> Result<PathBuf, ImageRunError> {
        start_run(dir)?;
        write_tree(
            &dir.join(WRITING_DIR),
            &[(MANIFEST_FILE.to_owned(), run.as_bytes().to_vec())],
        )?;
        finish_run(dir, refused, reports, packer).map(|(image, _)| image)
    }

    /// The trees in a run's directory, by name: passed, refused, and being written.
    fn trees(dir: &Path) -> [bool; 3] {
        [IMAGE_DIR, REFUSED_IMAGE_DIR, WRITING_DIR].map(|name| dir.join(name).exists())
    }

    #[test]
    fn the_feed_set_is_the_hash_of_its_sorted_hashes() {
        let set = FeedSet::of_hashes(["b", "a"]);
        assert_eq!(set.feeds, 2);
        // `printf 'a\nb\n' | sha256sum`: sorted, each followed by a newline.
        assert_eq!(
            set.sha256,
            "911169ddaaf146aff539f58c26c489af3b892dff0fe283c1c264c65ae5aa59a2"
        );
        assert_eq!(set, FeedSet::of_hashes(["a", "b"]));
        assert_ne!(set, FeedSet::of_hashes(["a", "c"]));
    }

    #[test]
    fn the_feed_set_of_a_run_leaves_duplicates_out() {
        use crate::feed_report::tests::entry;

        let run = TimesRun {
            entries: vec![
                entry("x", "b", None, None),
                entry("y", "a", None, None),
                entry("z", "a", Some("y"), None),
            ],
            tiles: "t".to_owned(),
            settings: "s".to_owned(),
        };
        assert_eq!(FeedSet::of(&run), FeedSet::of_hashes(["a", "b"]));
    }

    #[test]
    fn a_run_directory_never_holds_both_image_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let (passed, refused) = (
            dir.path().join(IMAGE_FILE),
            dir.path().join(REFUSED_IMAGE_FILE),
        );
        let reports: &[(&str, Vec<u8>)] = &[("checks.json", b"{}".to_vec())];
        // A first run's image passes; no earlier image is fine.
        assert_eq!(
            write(dir.path(), false, "a", reports, &PASSES).expect("written"),
            passed
        );
        assert!(passed.exists() && !refused.exists());
        assert_eq!(trees(dir.path()), [true, false, false]);
        // A rerun refused removes the image that passed before, and its tree: a refused
        // image's tree is never under the name a good one's has.
        assert_eq!(
            write(dir.path(), true, "b", reports, &PASSES).expect("written"),
            refused
        );
        assert!(!passed.exists() && refused.exists());
        assert_eq!(trees(dir.path()), [false, true, false]);
        assert_eq!(
            fs::read(dir.path().join(REFUSED_IMAGE_DIR).join(MANIFEST_FILE)).expect("reads"),
            b"b"
        );
        // And the reverse.
        assert_eq!(
            write(dir.path(), false, "c", reports, &PASSES).expect("written"),
            passed
        );
        assert!(passed.exists() && !refused.exists());
        assert_eq!(trees(dir.path()), [true, false, false]);
        assert_eq!(fs::read(&passed).expect("reads"), b"c");
        assert!(!dir.path().join(PACKING_FILE).exists());
    }

    #[test]
    fn a_run_that_fails_partway_leaves_no_image() {
        let dir = tempfile::tempdir().expect("a directory");
        let passed = dir.path().join(IMAGE_FILE);
        let reports = vec![("checks.json", b"{}".to_vec())];
        write(dir.path(), false, "a", &reports, &PASSES).expect("written");
        // A directory where a report goes: its write fails, as a full disk's would.
        fs::create_dir(dir.path().join("checks.txt")).expect("a directory");
        let failing = vec![
            ("checks.json", b"{\"new\":1}".to_vec()),
            ("checks.txt", b"x".to_vec()),
        ];
        assert!(write(dir.path(), false, "b", &failing, &PASSES).is_err());
        // The earlier image and its tree are gone, and this run's were never finished: its
        // tree is there only under the name of one being written.
        assert!(!passed.exists());
        assert!(!dir.path().join(REFUSED_IMAGE_FILE).exists());
        assert_eq!(trees(dir.path()), [false, false, true]);
        // Packing that fails partway leaves no image either, not even the half it packed.
        fs::remove_dir(dir.path().join("checks.txt")).expect("removed");
        write(dir.path(), true, "c", &reports, &PASSES).expect("written");
        assert_eq!(trees(dir.path()), [false, true, false]);
        assert!(write(dir.path(), false, "d", &reports, &Fake { fails: true }).is_err());
        for name in [IMAGE_FILE, REFUSED_IMAGE_FILE, PACKING_FILE] {
            assert!(!dir.path().join(name).exists(), "{name}");
        }
        assert_eq!(trees(dir.path()), [false, false, true]);
    }

    #[test]
    fn an_earlier_tree_is_replaced_whole() {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().join(WRITING_DIR);
        write_tree(
            &root,
            &[
                ("regions/1.json".to_owned(), b"1".to_vec()),
                (MANIFEST_FILE.to_owned(), b"m".to_vec()),
            ],
        )
        .expect("written");
        start_run(dir.path()).expect("started");
        write_tree(&root, &[(MANIFEST_FILE.to_owned(), b"n".to_vec())]).expect("written");
        assert!(!root.join("regions").exists());
        assert_eq!(fs::read(root.join(MANIFEST_FILE)).expect("reads"), b"n");
    }

    /// Set in the child process [`the_tree_has_fixed_permissions_whatever_the_umask`] starts.
    const UMASK_CHILD: &str = "VALINOR_SCHEDULE_PRIORS_UMASK_CHILD";

    #[test]
    fn the_tree_has_fixed_permissions_whatever_the_umask() {
        // A umask is the whole process's, so the test runs itself again in a child with a
        // tight one (a file would otherwise be made 0600) and checks the child's tree.
        if std::env::var_os(UMASK_CHILD).is_none() {
            let exe = std::env::current_exe().expect("the test binary");
            let child = Command::new("sh")
                .args(["-c", "umask 077 && exec \"$0\" \"$@\""])
                .arg(exe)
                .args([
                    "--exact",
                    "image_run::tests::the_tree_has_fixed_permissions_whatever_the_umask",
                ])
                .env(UMASK_CHILD, "1")
                .output()
                .expect("the child runs");
            let stdout = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success(), "{stdout}");
            // The test ran in the child, not none of them.
            assert!(stdout.contains("1 passed"), "{stdout}");
            return;
        }
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().join(IMAGE_DIR);
        write_tree(
            &root,
            &[
                ("regions/1.json".to_owned(), b"1".to_vec()),
                (MANIFEST_FILE.to_owned(), b"m".to_vec()),
            ],
        )
        .expect("written");
        // The umask applies here: a plain file is made without the tree's permissions.
        let plain = dir.path().join("plain");
        fs::write(&plain, b"x").expect("written");
        let mode = |path: &Path| fs::metadata(path).expect("there").permissions().mode() & 0o777;
        assert_eq!(mode(&plain), 0o600);
        for d in [root.clone(), root.join("regions")] {
            assert_eq!(mode(&d), 0o755, "{}", d.display());
        }
        for f in [root.join(MANIFEST_FILE), root.join("regions/1.json")] {
            assert_eq!(mode(&f), 0o644, "{}", f.display());
        }
        // A file written again keeps them.
        tree_file(&root.join(MANIFEST_FILE), b"n").expect("written");
        assert_eq!(mode(&root.join(MANIFEST_FILE)), 0o644);
    }

    fn config(previous: Option<PathBuf>) -> ImageConfig {
        ImageConfig {
            fit: FitConfig {
                stages: crate::match_run::MatchConfig {
                    feeds: PathBuf::from("/nonexistent"),
                    tiles: PathBuf::from("/nonexistent"),
                    valhalla_json: PathBuf::from("/nonexistent"),
                    out: PathBuf::from("/nonexistent"),
                    survey: crate::survey::SurveyOptions {
                        reference: crate::time::Day(20_000),
                    },
                    threads: 1,
                    only: Vec::new(),
                },
                jobs: crate::times_run::TimesJobs {
                    jobs: 1,
                    memory_budget: 1 << 30,
                },
                out: PathBuf::from("/nonexistent"),
                name: "n".to_owned(),
                options: crate::fit::FitOptions::design(15.0),
                areas: crate::fit_run::WrittenAreas::RegionsOnly,
            },
            previous,
        }
    }

    #[test]
    fn a_previous_image_that_cannot_be_read_fails_the_run_before_any_work() {
        let missing = config(Some(PathBuf::from("/nonexistent/priors.sqfs")));
        let error = run_image_with(&missing, &PASSES).expect_err("no previous image");
        assert!(
            matches!(&error, ImageRunError::Previous { problem, .. } if problem.contains("neither")),
            "{error}"
        );
        // A file that doesn't unpack.
        let file = tempfile::NamedTempFile::new().expect("a file");
        let unpacking = config(Some(file.path().to_owned()));
        let error = run_image_with(&unpacking, &PASSES).expect_err("doesn't unpack");
        assert!(matches!(error, ImageRunError::Previous { .. }), "{error}");
        // A directory that isn't an image.
        let dir = tempfile::tempdir().expect("a directory");
        let error = run_image_with(&config(Some(dir.path().to_owned())), &PASSES)
            .expect_err("not an image");
        assert!(matches!(error, ImageRunError::Previous { .. }), "{error}");
        // With none, the run gets as far as listing the (missing) feeds.
        let error = run_image_with(&config(None), &PASSES).expect_err("no feeds");
        assert!(
            matches!(error, ImageRunError::Fit(FitError::Run(_))),
            "{error}"
        );
    }

    #[test]
    fn a_run_name_must_be_plain_before_any_work() {
        let mut bad = config(Some(PathBuf::from("/nonexistent")));
        bad.fit.name = "../x".to_owned();
        assert!(matches!(
            run_image_with(&bad, &PASSES),
            Err(ImageRunError::Fit(FitError::Name(_)))
        ));
    }

    #[test]
    fn the_packer_runs_without_a_source_date_epoch() {
        // `mksquashfs` refuses to run with both the variable and the flags that set times.
        let command = Squashfs::command("mksquashfs", &["-version".as_ref()]);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        assert_eq!(removed, [SOURCE_DATE_EPOCH]);
    }

    #[test]
    fn the_fits_reports_are_refused_when_the_image_is() {
        use valinor_trace_report::CalendarDate;

        use crate::image_check::{Mismatch, SelfSufficiency};

        let dir = tempfile::tempdir().expect("a directory");
        let published = CalendarDate::new(2026, 12, 5).expect("a date");
        let fitted = Fitted {
            run: TimesRun {
                entries: Vec::new(),
                tiles: "t".to_owned(),
                settings: "s".to_owned(),
            },
            feeds: Vec::new(),
            out: crate::fit::fit(&[], &crate::fit::FitOptions::design(15.0)),
            grid: small_tree(&dir.path().join("tree")),
            written: Written::default(),
            published,
        };
        let config = config(None).fit;
        // The check on held-out patterns passes; whether each file is enough on its own is
        // what differs.
        let report = |differing: usize| {
            let checks = ImageChecks::new(
                published,
                FeedSet::of(&fitted.run),
                Vec::new(),
                SelfSufficiency {
                    regions: 1,
                    points: 1,
                    compared: 1,
                    mismatches: differing,
                    first_mismatches: (0..differing)
                        .map(|_| Mismatch {
                            region: CurveRegion::try_new(34 * 90 + 14).expect("a region"),
                            class: "primary",
                            lon: 0.0,
                            lat: 0.0,
                            seconds_of_week: 0,
                            alone: 1.0,
                            together: 0.9,
                        })
                        .collect(),
                },
                HoldoutCheck {
                    passes: true,
                    ..HoldoutCheck::default()
                },
                PreviousCheck::NotGiven,
            );
            let reports = reports(&fitted, &config, &checks).expect("reports");
            let of = |name: &str| {
                let (_, bytes) = reports.iter().find(|(n, _)| *n == name).expect(name);
                String::from_utf8(bytes.clone()).expect("text")
            };
            let json: serde_json::Value =
                serde_json::from_str(&of("report.json")).expect("report.json");
            let checks_json: serde_json::Value =
                serde_json::from_str(&of("checks.json")).expect("checks.json");
            assert_eq!(json["refused"], checks_json["refused"]);
            (
                checks.refused,
                json["refused"] == true,
                of("report.txt").contains(REFUSED_BY_THE_CHECKS),
            )
        };
        assert_eq!(report(0), (false, false, false));
        assert_eq!(report(1), (true, true, true));
    }

    // Tests with the real packer: CI doesn't install squashfs-tools.

    /// A small image's tree: two adjacent regions' files, with their rims, and the manifest.
    fn small_tree(dir: &Path) -> Grid {
        use valinor_sif::speed_profile::{Curve, PeriodValues, Values};
        use valinor_trace_report::CalendarDate;

        let day = CalendarDate::new(2026, 12, 5).expect("a date");
        let mut b = Grid::builder();
        for (id, depth) in [(34 * 90 + 14, 0.3), (33 * 90 + 14, 0.5)] {
            let region = CurveRegion::try_new(id).expect("a region");
            let hours: Vec<f64> = (0..168)
                .map(|t| if t % 24 == 17 { 1.0 } else { 0.25 })
                .collect();
            b.insert_curve(
                region,
                ClassGroup::Arterial,
                Curve::new(&hours).expect("a curve"),
            )
            .expect("a curve");
            for &class in ClassGroup::Arterial.classes() {
                let values = Values::new(
                    1.0,
                    PeriodValues {
                        weekday_am: depth,
                        weekday_pm: depth,
                        weekend: depth / 2.0,
                    },
                )
                .expect("values");
                b.insert_region_values(region, class, values)
                    .expect("values");
            }
        }
        let grid = b.build().expect("a grid");
        let files = split(&grid).expect("files");
        let manifest = ImageManifest::new(day, None, None, files.keys().copied());
        let mut tree: Tree = files
            .into_iter()
            .map(|(region, g)| {
                let json = SpeedProfile::from_grid(day, None, None, g)
                    .to_json_pretty()
                    .expect("encodes");
                (region_file_name(region), json.into_bytes())
            })
            .collect();
        tree.push((
            MANIFEST_FILE.to_owned(),
            manifest.to_json_pretty().expect("encodes").into_bytes(),
        ));
        write_tree(dir, &tree).expect("written");
        grid
    }

    #[test]
    #[ignore = "needs mksquashfs and unsquashfs"]
    fn the_same_tree_packs_to_the_same_bytes() {
        let dir = tempfile::tempdir().expect("a directory");
        small_tree(&dir.path().join("first"));
        // The same tree written again later, elsewhere.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        small_tree(&dir.path().join("second"));
        let (a, b) = (dir.path().join("a.sqfs"), dir.path().join("b.sqfs"));
        Squashfs.check_works().expect("works");
        Squashfs
            .pack(&dir.path().join("first"), &a)
            .expect("packed");
        Squashfs
            .pack(&dir.path().join("second"), &b)
            .expect("packed");
        let bytes = fs::read(&a).expect("reads");
        assert!(!bytes.is_empty());
        assert_eq!(bytes, fs::read(&b).expect("reads"));
    }

    #[test]
    #[ignore = "needs mksquashfs and unsquashfs"]
    fn the_packer_is_tried_before_any_work() {
        Squashfs.check_works().expect("works");
    }

    #[test]
    #[ignore = "needs mksquashfs and unsquashfs"]
    fn a_packed_image_reads_back_as_a_previous_image() {
        let dir = tempfile::tempdir().expect("a directory");
        let tree = dir.path().join("tree");
        let grid = small_tree(&tree);
        let packed = dir.path().join("priors.sqfs");
        Squashfs.pack(&tree, &packed).expect("packed");
        for path in [&packed, &tree] {
            let previous = read_previous(path, &Squashfs).expect("read back");
            assert_eq!(previous.grid, grid);
            assert_eq!(previous.regions.len(), 2);
        }
        // Not a squashfs image.
        let other = dir.path().join("other.sqfs");
        fs::write(&other, b"not an image").expect("written");
        assert!(matches!(
            read_previous(&other, &Squashfs),
            Err(ImageRunError::Previous { .. })
        ));
    }
}
