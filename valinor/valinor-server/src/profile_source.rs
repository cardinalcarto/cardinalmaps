//! Where `--speed-profile` comes from.
//!
//! The source is a local path or an `http`/`https` URL, naming one of:
//!
//! - a **priors image**: one priors file per 4° region and a manifest
//!   (`valinor_sif::speed_profile`'s image; see "Stage 5" in
//!   `docs/traffic-priors-from-schedules.md`), packed as a squashfs file (`priors.sqfs`, as
//!   `valinor-schedule-priors image` writes it), or, on local disk, as the directory holding
//!   its `manifest.json`;
//! - a **profile**: one file of `valinor_sif::speed_profile`'s JSON;
//! - a **pointer** (`valinor_sif::speed_profile::SpeedProfilePointer`) to a packed image or a
//!   profile, whose file is relative to the pointer's own location. A job publishes dated
//!   images and moves one pointer from one to the next (`cardinal-publish
//!   schedule-priors-latest`).
//!
//! It is read once, as the server starts, and the server serves only once it is read and
//! checked: an image's every file gets every check a profile gets, and the files must fit
//! together into one grid, which is what costing sees. If the source can't be fetched or a
//! check fails, the server doesn't come up. There is no reload while running: a new image is
//! rolled out by restarting the server (in Kubernetes, a rolling restart, which stops with the
//! old servers still serving if the new ones don't come up).
//!
//! A packed image is read in memory (the server mounts nothing and writes no file). Every
//! read has a size limit (`--speed-profile-max-bytes`): each file read from the source, what
//! a packed image unpacks to, and the files of an image's directory together. A fetch has
//! timeouts and no retries.
//!
//! Control scales (`--control-scales`) are checked against the tiles at start-up, and belong
//! to the tiles, not the profile: the scales multiply whatever delay the profile gives.

use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use backhand::{FilesystemReader, InnerNode};
use ureq::http::Uri;
use valinor_sif::SpeedProfile;
use valinor_sif::speed_profile::{
    Image, ImageError, MANIFEST_FILE, SpeedProfileDocument, read_image_with,
};

/// How long connecting to a URL may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole fetch may take, body included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(300);

/// A place to read a profile or pointer from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    /// A local file.
    Path(PathBuf),
    /// An `http` or `https` URL, without a fragment.
    Url(String),
}

impl FromStr for Location {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            if s.is_empty() {
                bail!("the speed profile's location is empty");
            }
            return Ok(Self::Path(PathBuf::from(s)));
        }
        let uri: Uri = s
            .parse()
            .with_context(|| format!("parse the speed profile URL {s:?}"))?;
        if uri.authority().is_none() {
            bail!("the speed profile URL {s:?} has no host");
        }
        Ok(Self::Url(s.split('#').next().unwrap_or(s).to_owned()))
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(p) => write!(f, "{}", p.display()),
            Self::Url(u) => f.write_str(u),
        }
    }
}

impl Location {
    /// The location of `file` (a pointer's, already checked to be a relative name of plain
    /// segments) relative to this one: beside it in its directory, or for a URL, after the last
    /// `/` of its path, with no query.
    fn join(&self, file: &str) -> anyhow::Result<Self> {
        match self {
            Self::Path(p) => Ok(Self::Path(
                p.parent().unwrap_or_else(|| Path::new("")).join(file),
            )),
            Self::Url(u) => {
                let uri: Uri = u.parse().with_context(|| format!("parse {u:?}"))?;
                let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
                    bail!("the speed profile URL {u:?} has no scheme or host");
                };
                let path = uri.path();
                let directory = path.rfind('/').map_or("/", |i| &path[..=i]);
                Ok(Self::Url(format!(
                    "{scheme}://{authority}{directory}{file}"
                )))
            }
        }
    }
}

/// What reads a location: an HTTP agent with timeouts, and a size limit for every read.
pub(crate) struct Fetcher {
    agent: ureq::Agent,
    max_bytes: u64,
}

impl Fetcher {
    pub(crate) fn new(max_bytes: u64) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(FETCH_TIMEOUT))
            .user_agent(concat!("valinor-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self { agent, max_bytes }
    }

    /// A location's bytes, at most `max_bytes` of them.
    fn read(&self, location: &Location) -> anyhow::Result<Vec<u8>> {
        match location {
            Location::Path(path) => {
                let file = std::fs::File::open(path)
                    .with_context(|| format!("read {}", path.display()))?;
                // One byte past the limit tells a file at the limit from one over it, even if
                // the file grows while it is read.
                let mut bytes = Vec::new();
                file.take(self.max_bytes.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .with_context(|| format!("read {}", path.display()))?;
                if bytes.len() as u64 > self.max_bytes {
                    bail!(
                        "{} is more than the limit of {} bytes",
                        path.display(),
                        self.max_bytes
                    );
                }
                Ok(bytes)
            }
            Location::Url(url) => {
                // Statuses other than 2xx are errors (the agent's default).
                let mut response = self
                    .agent
                    .get(url)
                    .call()
                    .with_context(|| format!("fetch {url}"))?;
                response
                    .body_mut()
                    .with_config()
                    .limit(self.max_bytes)
                    .read_to_vec()
                    .with_context(|| format!("read {url} (at most {} bytes)", self.max_bytes))
            }
        }
    }
}

/// The bytes a squashfs image starts with (little-endian, as `mksquashfs` writes it).
const SQUASHFS_MAGIC: &[u8] = b"hsqs";

/// Reads a packed image, in memory: the manifest and the files it lists, which may together
/// unpack to at most `max_bytes`.
///
/// # Errors
///
/// Fails if the bytes aren't a squashfs image this build reads (version 4, compressed with
/// zstd or not at all); if the manifest or a file it lists isn't in it as a plain file,
/// doesn't unpack, isn't UTF-8, or takes the unpacked size over the limit; or as
/// `read_image_with`.
fn read_packed(bytes: Vec<u8>, max_bytes: u64) -> anyhow::Result<Image> {
    let filesystem = FilesystemReader::from_reader(Cursor::new(bytes))
        .map_err(|e| anyhow!("it isn't a SquashFS image this build reads: {e}"))?;
    // Plain files by their path in the image, without the root's `/`.
    let files: BTreeMap<&str, _> = filesystem
        .files()
        .filter_map(|node| {
            let InnerNode::File(file) = &node.inner else {
                return None;
            };
            let name = node.fullpath.strip_prefix("/").ok()?.to_str()?;
            Some((name, file))
        })
        .collect();
    let mut left = max_bytes;
    let image = read_image_with(|name| {
        let unfit = |problem: String| ImageError::File {
            file: name.to_owned(),
            problem,
        };
        let file = files
            .get(name)
            .ok_or_else(|| unfit("it isn't in the image, as a plain file".to_owned()))?;
        let length = file.file_len() as u64;
        if length > left {
            return Err(unfit(format!(
                "with it, the image unpacks to more than the limit of {max_bytes} bytes"
            )));
        }
        left -= length;
        let mut unpacked = Vec::new();
        // One byte past its size tells a file of its size from one that unpacks to more.
        filesystem
            .file(file)
            .reader()
            .take(length.saturating_add(1))
            .read_to_end(&mut unpacked)
            .map_err(|e| unfit(format!("it doesn't unpack: {e}")))?;
        if unpacked.len() as u64 != length {
            return Err(unfit("it doesn't unpack to its size".to_owned()));
        }
        String::from_utf8(unpacked).map_err(|_| unfit(NOT_UTF8.to_owned()))
    })?;
    Ok(image)
}

/// Reads an image's directory: the manifest and the files it lists, which may together be at
/// most `max_bytes`.
///
/// # Errors
///
/// Fails if the manifest or a file it lists can't be read, isn't UTF-8, or takes the files'
/// size over the limit; or as `read_image_with`.
fn read_directory(dir: &Path, max_bytes: u64) -> Result<Image, ImageError> {
    let mut left = max_bytes;
    read_image_with(|name| {
        let path = dir.join(name);
        let unread = |source| ImageError::Io {
            path: path.clone(),
            source,
        };
        let unfit = |problem: String| ImageError::File {
            file: name.to_owned(),
            problem,
        };
        let mut bytes = Vec::new();
        // One byte past what is left tells a file that fits from one that doesn't, even if
        // the file grows while it is read.
        std::fs::File::open(&path)
            .map_err(unread)?
            .take(left.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(unread)?;
        let length = bytes.len() as u64;
        if length > left {
            return Err(unfit(format!(
                "with it, the image is more than the limit of {max_bytes} bytes"
            )));
        }
        left -= length;
        String::from_utf8(bytes).map_err(|_| unfit(NOT_UTF8.to_owned()))
    })
}

/// What is wrong with an image's file that isn't text.
const NOT_UTF8: &str = "it isn't UTF-8 text";

/// What a location holds.
enum Found {
    /// A profile: one file's, or an image's files together (with how many files it has).
    Profile(Box<SpeedProfile>, Option<usize>),
    /// A pointer to another file.
    Pointer(String),
}

/// What [`load`] loaded.
#[derive(Debug)]
pub(crate) struct Loaded {
    /// The profile costing takes: one file's, or an image's files together.
    pub(crate) profile: SpeedProfile,
    /// The file or directory it came from: the source, or the file the source points to.
    pub(crate) file: Location,
    /// For an image, how many region files it has.
    pub(crate) image_files: Option<usize>,
}

/// Reads one location: an image's directory, a packed image, a profile, or a pointer.
fn read(location: &Location, fetcher: &Fetcher) -> anyhow::Result<Found> {
    let image = |image: Image| Found::Profile(Box::new(image.profile), Some(image.files.len()));
    if let Location::Path(path) = location
        && path.is_dir()
    {
        if !path.join(MANIFEST_FILE).is_file() {
            bail!(
                "{} is a directory without a {MANIFEST_FILE}: not a priors image",
                path.display()
            );
        }
        return Ok(image(
            read_directory(path, fetcher.max_bytes)
                .with_context(|| format!("read the image {location}"))?,
        ));
    }
    let bytes = fetcher.read(location)?;
    if bytes.starts_with(SQUASHFS_MAGIC) {
        return Ok(image(
            read_packed(bytes, fetcher.max_bytes)
                .with_context(|| format!("read the image {location}"))?,
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        anyhow!("{location} is neither a SquashFS image nor UTF-8 text (a profile or a pointer)")
    })?;
    Ok(
        match SpeedProfileDocument::from_json(&text).with_context(|| format!("read {location}"))? {
            SpeedProfileDocument::Profile(profile) => Found::Profile(profile, None),
            SpeedProfileDocument::Pointer(pointer) => Found::Pointer(pointer.file().to_owned()),
        },
    )
}

/// Reads the source, and the file it points to if it is a pointer, and checks what it finds
/// (see the module documentation).
///
/// # Errors
///
/// Fails if a file can't be read (or is too large), isn't a valid image, profile, or pointer,
/// or a pointer names another pointer.
pub(crate) fn load(source: &Location, fetcher: &Fetcher) -> anyhow::Result<Loaded> {
    let (file, found) = match read(source, fetcher)? {
        Found::Pointer(name) => {
            let file = source.join(&name)?;
            let found = read(&file, fetcher)?;
            (file, found)
        }
        found @ Found::Profile(..) => (source.clone(), found),
    };
    match found {
        Found::Profile(profile, image_files) => Ok(Loaded {
            profile: *profile,
            file,
            image_files,
        }),
        Found::Pointer(_) => {
            bail!("{file} is a pointer: a pointer names an image or a profile, not a pointer")
        }
    }
}

/// A line about a profile, for the log.
pub(crate) fn describe(profile: &SpeedProfile) -> String {
    let mut parts = vec![match profile.published() {
        Some(published) => format!("version {}, published {published}", profile.version()),
        None => format!("version {}", profile.version()),
    }];
    let regions: Vec<&str> = profile.region_names().collect();
    if !regions.is_empty() {
        parts.push(format!("regions {}", regions.join(", ")));
    }
    let mut multipliers = false;
    if let Some(grid) = profile.grid() {
        let (curves, region_values, cells, controls) = grid.counts();
        parts.push(format!(
            "a grid of {curves} curves, {region_values} curve region values, {cells} cell \
             values, and {controls} control multipliers"
        ));
        multipliers = controls > 0;
    }
    let delays: Vec<&str> = profile.regions_with_control_delays().collect();
    let mut table = if delays.is_empty() {
        "control delays from the compiled-in table".to_owned()
    } else {
        format!(
            "control delays from regions {} (the compiled-in table elsewhere)",
            delays.join(", ")
        )
    };
    if multipliers {
        table.push_str(", times the grid's multipliers where it has them");
    }
    parts.push(table);
    parts.join("; ")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use backhand::compression::Compressor;
    use backhand::{FilesystemCompressor, FilesystemWriter, NodeHeader};
    use serde_json::json;
    use valinor_sif::speed_profile::{
        Curve, Grid, ImageManifest, PeriodValues, SpeedProfilePointer, Values, region_file_name,
        split,
    };
    use valinor_trace_report::{CalendarDate, ClassGroup, CurveRegion};

    use super::*;

    /// A version 1 profile of one region over Andorra with every class's time times `factor`.
    fn profile_json(factor: f64) -> String {
        let class = json!({
            "weekday": vec![factor; 24],
            "saturday": vec![factor; 24],
            "sunday": vec![factor; 24],
            "untimed": factor,
            "free_flow": factor,
        });
        json!({
            "format": "valinor_speed_profile",
            "version": 1,
            "regions": [{
                "name": format!("times {factor}"),
                "area": {"type": "Polygon", "coordinates": [[
                    [0.0, 41.0], [3.0, 41.0], [3.0, 44.0], [0.0, 44.0], [0.0, 41.0]
                ]]},
                "taper_m": 0,
                "classes": {"primary": class},
                "keep_default": ["motorway", "trunk", "secondary", "tertiary", "unclassified",
                                 "residential", "service_other"],
            }],
        })
        .to_string()
    }

    fn pointer_json(file: &str) -> String {
        SpeedProfilePointer::new(file)
            .expect("valid")
            .to_json()
            .expect("writes")
    }

    fn fetcher() -> Fetcher {
        Fetcher::new(1 << 20)
    }

    fn path(path: &Path) -> Location {
        Location::Path(path.to_owned())
    }

    fn write(path: &Path, bytes: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("a directory");
        }
        std::fs::write(path, bytes).expect("write");
    }

    /// The region name of a loaded profile (which says which file it came from).
    fn named(loaded: &Loaded) -> Option<&str> {
        loaded.profile.region_names().next()
    }

    /// An image's tree, each file by its name in it, and the grid its files together are:
    /// arterial priors of a depth for each curve region given, with the rims `split` gives.
    pub(crate) fn image_tree(regions: &[(u16, f64)]) -> (Vec<(String, Vec<u8>)>, Grid) {
        let day = CalendarDate::new(2026, 12, 5).expect("a date");
        let mut b = Grid::builder();
        for &(id, depth) in regions {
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
                let depths = PeriodValues {
                    weekday_am: depth,
                    weekday_pm: depth,
                    weekend: depth / 2.0,
                };
                b.insert_region_values(region, class, Values::new(1.0, depths).expect("values"))
                    .expect("values");
            }
        }
        let grid = b.build().expect("a grid");
        let files = split(&grid).expect("files");
        let manifest = ImageManifest::new(day, None, None, files.keys().copied());
        let mut tree: Vec<(String, Vec<u8>)> = files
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
        (tree, grid)
    }

    /// A tree packed as a squashfs image (zstd), in memory.
    pub(crate) fn pack(tree: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut writer = FilesystemWriter::default();
        writer.set_compressor(FilesystemCompressor::new(Compressor::Zstd, None).expect("zstd"));
        let header = NodeHeader::default();
        for (name, bytes) in tree {
            if let Some(parent) = Path::new(name).parent() {
                writer.push_dir_all(parent, header).expect("a directory");
            }
            writer
                .push_file(Cursor::new(bytes.clone()), name, header)
                .expect("a file");
        }
        let mut packed = Cursor::new(Vec::new());
        writer.write(&mut packed).expect("packs");
        packed.into_inner()
    }

    /// A packed image cut short: without the last byte it uses, or with half of them. (An
    /// image is padded to 4 KiB, and losing only padding loses nothing.)
    pub(crate) fn cut_short(packed: &[u8], half: bool) -> &[u8] {
        // The superblock's `bytes_used`, a little-endian u64 at byte 40.
        let used = u64::from_le_bytes(packed[40..48].try_into().expect("eight bytes"));
        let used = usize::try_from(used).expect("fits");
        assert!(used <= packed.len());
        &packed[..if half { used / 2 } else { used - 1 }]
    }

    /// Two adjacent regions (Seattle's and Portland's), each holding the other's rim.
    const TWO_REGIONS: [(u16, f64); 2] = [(34 * 90 + 14, 0.3), (33 * 90 + 14, 0.5)];

    #[test]
    fn locations_are_paths_or_urls() {
        assert_eq!(
            "kcm.json".parse::<Location>().expect("a path"),
            Location::Path(PathBuf::from("kcm.json"))
        );
        assert_eq!(
            "HTTPS://example.com/p/latest.json#x"
                .parse::<Location>()
                .expect("a URL"),
            Location::Url("HTTPS://example.com/p/latest.json".to_owned())
        );
        assert!("".parse::<Location>().is_err());
        assert!("https://".parse::<Location>().is_err());
        assert!("http:///nohost".parse::<Location>().is_err());
    }

    #[test]
    fn pointers_name_files_beside_them() {
        let join = |base: &str, file: &str| {
            base.parse::<Location>()
                .expect("a location")
                .join(file)
                .expect("joins")
        };
        assert_eq!(
            join("/srv/priors/latest.json", "2026-11-29.json"),
            Location::Path(PathBuf::from("/srv/priors/2026-11-29.json"))
        );
        assert_eq!(
            join("latest.json", "runs/a.json"),
            Location::Path(PathBuf::from("runs/a.json"))
        );
        assert_eq!(
            join(
                "https://bucket.example/priors/latest.json?x=1",
                "2026-11-29.json"
            ),
            Location::Url("https://bucket.example/priors/2026-11-29.json".to_owned())
        );
        assert_eq!(
            join("http://localhost:8080", "a.json"),
            Location::Url("http://localhost:8080/a.json".to_owned())
        );
        assert_eq!(
            join("http://localhost:8080/dir/", "a.json"),
            Location::Url("http://localhost:8080/dir/a.json".to_owned())
        );
    }

    #[test]
    fn a_profile_loads_alone_or_through_a_pointer() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("2026-11-28.json");
        write(&file, profile_json(1.5));
        let loaded = load(&path(&file), &fetcher()).expect("loads");
        assert_eq!(named(&loaded), Some("times 1.5"));
        assert_eq!((loaded.file, loaded.image_files), (path(&file), None));
        // A pointer: the file it names, beside it.
        let latest = dir.path().join("latest.json");
        write(&latest, pointer_json("2026-11-28.json"));
        let loaded = load(&path(&latest), &fetcher()).expect("loads");
        assert_eq!(named(&loaded), Some("times 1.5"));
        assert_eq!(loaded.file, path(&file));
    }

    #[test]
    fn a_source_that_is_broken_fails_the_load() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("profile.json");
        let fails = |text: &[u8], says: &str| {
            write(&file, text);
            let error = load(&path(&file), &fetcher()).expect_err("fails");
            assert!(format!("{error:#}").contains(says), "{error:#}");
        };
        // JSON that doesn't parse, a profile that fails its checks, a pointer out of its
        // directory, a file over the size limit, and bytes that are nothing known.
        fails(b"{", "parse");
        fails(profile_json(20.0).as_bytes(), "profile.json");
        fails(
            br#"{"format": "valinor_speed_profile_pointer", "version": 1, "file": "../a.json"}"#,
            "pointer",
        );
        fails("x".repeat(2 << 20).as_bytes(), "more than the limit");
        fails(&[0xff, 0xfe, 0x00], "neither a SquashFS image nor UTF-8");
        // A pointer to a missing file, and to a pointer.
        fails(pointer_json("gone.json").as_bytes(), "gone.json");
        write(&dir.path().join("other.json"), pointer_json("profile.json"));
        fails(pointer_json("other.json").as_bytes(), "not a pointer");
        // A file that's gone, and a directory that isn't an image.
        std::fs::remove_file(&file).expect("remove");
        assert!(load(&path(&file), &fetcher()).is_err());
        let error = load(&path(dir.path()), &fetcher()).expect_err("fails");
        assert!(
            format!("{error:#}").contains("not a priors image"),
            "{error:#}"
        );
    }

    #[test]
    fn an_image_loads_packed_or_as_its_directory() {
        let dir = tempfile::tempdir().expect("a directory");
        let (tree, grid) = image_tree(&TWO_REGIONS);
        // Its directory.
        let unpacked = dir.path().join("image");
        for (name, bytes) in &tree {
            write(&unpacked.join(name), bytes);
        }
        let loaded = load(&path(&unpacked), &fetcher()).expect("loads");
        assert_eq!(loaded.profile.grid(), Some(&grid));
        assert_eq!(
            (loaded.file, loaded.image_files),
            (path(&unpacked), Some(2))
        );
        // Packed, whatever its name.
        let packed = dir.path().join("releases/2026-12-11/priors.sqfs");
        write(&packed, pack(&tree));
        let loaded = load(&path(&packed), &fetcher()).expect("loads");
        assert_eq!(loaded.profile.grid(), Some(&grid));
        assert_eq!((loaded.file, loaded.image_files), (path(&packed), Some(2)));
        // Through the pointer `cardinal-publish schedule-priors-latest` writes.
        let latest = dir.path().join("releases/latest.json");
        write(&latest, pointer_json("2026-12-11/priors.sqfs"));
        let loaded = load(&path(&latest), &fetcher()).expect("loads");
        assert_eq!(loaded.profile.grid(), Some(&grid));
        assert_eq!((loaded.file, loaded.image_files), (path(&packed), Some(2)));
        // What costing takes is a version 4 grid alone, of the manifest's date.
        assert_eq!(loaded.profile.version(), 4);
        assert_eq!(loaded.profile.published(), CalendarDate::new(2026, 12, 5));
    }

    /// The image `mksquashfs` packed of [`TWO_REGIONS`]' tree, with the flags
    /// `valinor-schedule-priors image` packs with: what a server reads in production, which
    /// the in-memory packer of these tests may not write the same way.
    const MKSQUASHFS_FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/priors-two-regions.sqfs"
    );

    #[test]
    fn an_image_mksquashfs_packed_loads() {
        let (_, grid) = image_tree(&TWO_REGIONS);
        let loaded = load(&path(Path::new(MKSQUASHFS_FIXTURE)), &fetcher()).expect("loads");
        // If the tree changed, pack the fixture again: `the_fixture_is_packed_by_mksquashfs`.
        assert_eq!(loaded.profile.grid(), Some(&grid));
        assert_eq!(loaded.image_files, Some(2));
    }

    #[test]
    #[ignore = "writes the fixture; needs mksquashfs"]
    fn the_fixture_is_packed_by_mksquashfs() {
        let dir = tempfile::tempdir().expect("a directory");
        let (tree, _) = image_tree(&TWO_REGIONS);
        for (name, bytes) in &tree {
            write(&dir.path().join(name), bytes);
        }
        // `valinor-schedule-priors`' `Squashfs::pack`, at its zstd level.
        let status = std::process::Command::new("mksquashfs")
            .arg(dir.path())
            .arg(MKSQUASHFS_FIXTURE)
            .args("-noappend -quiet -no-progress -comp zstd -Xcompression-level 19".split(' '))
            .args("-b 131072 -no-xattrs -all-root -mkfs-time 0 -all-time 0".split(' '))
            .env_remove("SOURCE_DATE_EPOCH")
            .status()
            .expect("mksquashfs runs");
        assert!(status.success());
    }

    #[test]
    fn an_image_that_is_broken_fails_the_load() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("priors.sqfs");
        let (tree, _) = image_tree(&TWO_REGIONS);
        let fails = |bytes: &[u8], fetcher: &Fetcher, says: &str| {
            write(&file, bytes);
            let error = load(&path(&file), fetcher).expect_err("fails");
            assert!(format!("{error:#}").contains(says), "{error:#}");
        };
        let packed = pack(&tree);
        // A download cut short, by a byte or by half, and bytes with only the magic. The
        // image `mksquashfs` packed likewise.
        let fixture = std::fs::read(MKSQUASHFS_FIXTURE).expect("the fixture");
        for image in [&packed, &fixture] {
            for half in [false, true] {
                fails(cut_short(image, half), &fetcher(), "read the image");
            }
        }
        fails(b"hsqs and nothing else", &fetcher(), "SquashFS");
        // No manifest, and a file the manifest lists missing.
        let (manifest, regions): (Vec<_>, Vec<_>) =
            tree.iter().cloned().partition(|(n, _)| n == MANIFEST_FILE);
        fails(
            &pack(&regions),
            &fetcher(),
            "manifest.json: it isn't in the image",
        );
        let mut missing = manifest.clone();
        missing.push(regions[0].clone());
        fails(&pack(&missing), &fetcher(), "it isn't in the image");
        // A file that isn't a profile, and one that isn't the region's: a rim that disagrees.
        let mut garbled = tree.clone();
        garbled[0].1 = b"{".to_vec();
        fails(&pack(&garbled), &fetcher(), &garbled[0].0);
        let (other, _) = image_tree(&[(TWO_REGIONS[0].0, 0.4), TWO_REGIONS[1]]);
        let mut mixed = tree.clone();
        mixed[0] = other[0].clone();
        fails(&pack(&mixed), &fetcher(), "read the image");
        // An image that unpacks to more than the limit, though packed it is under it.
        let unpacked: usize = tree.iter().map(|(_, b)| b.len()).sum();
        assert!(packed.len() < unpacked / 2);
        let tight = Fetcher::new(unpacked as u64 - 1);
        fails(&packed, &tight, "unpacks to more than the limit");
        // At the limit it loads.
        write(&file, &packed);
        assert!(load(&path(&file), &Fetcher::new(unpacked as u64)).is_ok());
        // The image's directory has the same limit, on its files together.
        let unpacked_dir = dir.path().join("image");
        for (name, bytes) in &tree {
            write(&unpacked_dir.join(name), bytes);
        }
        let error = load(&path(&unpacked_dir), &tight).expect_err("fails");
        let error = format!("{error:#}");
        assert!(error.contains("is more than the limit"), "{error}");
        assert!(load(&path(&unpacked_dir), &Fetcher::new(unpacked as u64)).is_ok());
        // A file that isn't text is said to be that, packed or not.
        let mut binary = tree.clone();
        binary[0].1 = vec![0xff, 0xfe, 0x00];
        fails(&pack(&binary), &fetcher(), "it isn't UTF-8 text");
        write(&unpacked_dir.join(&binary[0].0), &binary[0].1);
        let error = load(&path(&unpacked_dir), &fetcher()).expect_err("fails");
        assert!(format!("{error:#}").contains("it isn't UTF-8 text"));
    }

    #[test]
    fn a_damaged_image_is_said_not_to_unpack() {
        const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("priors.sqfs");
        let (tree, _) = image_tree(&TWO_REGIONS);
        // The files' compressed bytes come first in an image, before its tables: damage
        // the start of the first zstd frame, in the in-memory packer's image and in
        // `mksquashfs`'s.
        let fixture = std::fs::read(MKSQUASHFS_FIXTURE).expect("the fixture");
        for mut image in [pack(&tree), fixture] {
            let frame = image
                .windows(ZSTD_MAGIC.len())
                .position(|w| w == ZSTD_MAGIC)
                .expect("a zstd frame");
            for byte in &mut image[frame..frame + ZSTD_MAGIC.len()] {
                *byte ^= 0xff;
            }
            write(&file, &image);
            let error = load(&path(&file), &fetcher()).expect_err("fails");
            let error = format!("{error:#}");
            // The library's reason follows.
            let (_, reason) = error.split_once("it doesn't unpack: ").expect(&error);
            assert!(!reason.is_empty(), "{error}");
            assert!(!error.contains("UTF-8"), "{error}");
        }
    }

    /// A file the test server serves: its path, and its bytes.
    type Served = (String, Vec<u8>);

    /// A one-thread HTTP server of fixed files, counting the requests for each path.
    struct Files {
        address: String,
        hits: Arc<Mutex<Vec<String>>>,
    }

    impl Files {
        fn serve(files: Arc<Mutex<Vec<Served>>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
            let address = format!("http://{}", listener.local_addr().expect("an address"));
            let hits = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&hits);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let path = line.split(' ').nth(1).unwrap_or("").to_owned();
                    // The rest of the head.
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).map_or(true, |n| n == 0)
                            || header == "\r\n"
                        {
                            break;
                        }
                    }
                    seen.lock().expect("lock").push(path.clone());
                    let body = files
                        .lock()
                        .expect("lock")
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|(_, b)| b.clone());
                    let response = match body {
                        Some(b) => {
                            let mut response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                b.len()
                            )
                            .into_bytes();
                            response.extend(b);
                            response
                        }
                        None => {
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_vec()
                        }
                    };
                    let _ = stream.write_all(&response);
                    let _ = stream.read(&mut [0; 1]);
                }
            });
            Self { address, hits }
        }

        fn hits(&self, path: &str) -> usize {
            self.hits
                .lock()
                .expect("lock")
                .iter()
                .filter(|p| *p == path)
                .count()
        }
    }

    #[test]
    fn urls_load_as_paths_do() {
        let (tree, grid) = image_tree(&TWO_REGIONS);
        let files = Arc::new(Mutex::new(vec![
            (
                "/priors/latest.json".to_owned(),
                pointer_json("2026-12-11/priors.sqfs").into_bytes(),
            ),
            ("/priors/2026-12-11/priors.sqfs".to_owned(), pack(&tree)),
            ("/priors/a.json".to_owned(), profile_json(1.5).into_bytes()),
            ("/priors/big.json".to_owned(), vec![b'x'; 2 << 20]),
        ]));
        let server = Files::serve(Arc::clone(&files));
        let url = |path: &str| -> Location {
            format!("{}{path}", server.address).parse().expect("a URL")
        };
        // A pointer to an image: each is fetched once.
        let loaded = load(&url("/priors/latest.json"), &fetcher()).expect("loads");
        assert_eq!(loaded.profile.grid(), Some(&grid));
        assert_eq!(loaded.file, url("/priors/2026-12-11/priors.sqfs"));
        assert_eq!(server.hits("/priors/latest.json"), 1);
        assert_eq!(server.hits("/priors/2026-12-11/priors.sqfs"), 1);
        // An image and a profile named directly.
        let loaded = load(&url("/priors/2026-12-11/priors.sqfs"), &fetcher()).expect("loads");
        assert_eq!(loaded.image_files, Some(2));
        let loaded = load(&url("/priors/a.json"), &fetcher()).expect("loads");
        assert_eq!(named(&loaded), Some("times 1.5"));
        // Missing (404) and too large fail, each fetched once (no retries).
        for (name, path) in [
            ("gone.sqfs", "/priors/gone.sqfs"),
            ("big.json", "/priors/big.json"),
        ] {
            files.lock().expect("lock")[0].1 = pointer_json(name).into_bytes();
            assert!(
                load(&url("/priors/latest.json"), &fetcher()).is_err(),
                "{name}"
            );
            assert_eq!(server.hits(path), 1);
        }
    }
}
