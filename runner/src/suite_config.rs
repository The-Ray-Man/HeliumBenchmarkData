//! Parsing of the benchmark suite configuration (e.g. `runner/suite.example.json`).

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use log::{debug, info};
use regex::Regex;
use serde::{Deserialize, Deserializer};

/// Top-level suite configuration file, the single source of every setting.
///
/// Relative paths in it are resolved against the directory of the file.
/// Every field is required, except those that are `Option`s or lists that
/// may be empty.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteConfig {
    /// Toolchain passed to rustup as `+toolchain` for `rustc` and for
    /// rebuilding Helium; `None` uses the default
    /// resolution (`rust-toolchain.toml`, then rustup's default).
    #[serde(default)]
    pub rustc_toolchain: Option<String>,
    /// Command used to start the JVM. A bare name is looked up on `PATH`.
    pub java: PathBuf,
    pub silicon: SiliconConfig,
    pub helium: HeliumConfig,
    /// Directory holding one folder per suite (`<suites_dir>/<suite>/<family>/...`).
    pub suites_dir: PathBuf,
    /// How often every benchmark is measured.
    pub repeat_runs: usize,
    /// Untimed runs before the measured ones, per benchmark and tool.
    pub warmup_runs: usize,
    /// Seconds after which a single run is killed; `None` means no limit.
    #[serde(default)]
    pub timeout: Option<f64>,
    pub suites: Vec<Suite>,
}

/// Where Helium is built: its `verify` binary is rebuilt with the release
/// profile before measuring, so the measured build matches the checkout.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeliumConfig {
    /// Helium's crate (the folder with its `Cargo.toml`), a git checkout of
    /// the Helium repository.
    #[serde(rename = "crate")]
    pub crate_dir: PathBuf,
    /// Cargo target directory for the build; e.g. `<crate>/target`, or a
    /// folder outside the checkout to keep the build cache.
    pub target_dir: PathBuf,
    /// First commit on Helium's `main` that CI benchmarks (full hash); every
    /// main commit from it on is kept.
    #[serde(deserialize_with = "deserialize_commit")]
    pub start_commit: String,
    /// Which files get their Z3 queries logged (table `z3_queries`); absent:
    /// none.
    #[serde(default)]
    pub z3_log: Option<Z3LogConfig>,
}

/// When a file's Z3 queries are worth logging, judged from its timed Helium
/// runs (medians over the iterations). Any one criterion selects the file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Z3LogConfig {
    /// Z3 took at least this many seconds (`z3_timing` build + solve + init).
    pub min_z3_seconds: f64,
    /// Z3 took at least this share (0..1) of Helium's own time ...
    pub min_z3_share: f64,
    /// ... and at least this many seconds, so tiny files do not qualify by share.
    pub min_share_z3_seconds: f64,
    /// Z3 answered `unknown` at least this often.
    pub min_unknown: u64,
}

/// How to run Silicon in a warmed-up JVM.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiliconConfig {
    /// Silicon's fat jar, used as the class path of the warm driver.
    pub jar: PathBuf,
    /// Arguments for the JVM, e.g. `-Xss128m`.
    pub jvm_args: Vec<String>,
    /// Extra arguments passed to Silicon for every file.
    pub args: Vec<String>,
    pub warm: WarmConfig,
}

/// How each new Silicon JVM is warmed up before it is measured.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WarmConfig {
    /// Directories searched recursively for warm-up `.vpr` files.
    pub corpus: Vec<PathBuf>,
    /// Seconds spent warming up each new JVM.
    pub warmup_s: f64,
    /// Silicon's own `--timeout` for each warm-up file, so one slow file
    /// cannot take the whole budget.
    pub file_timeout_s: u64,
}

/// A benchmark suite, corresponding to a directory under `suites/`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub name: String,
    /// Whether the suite is run; lets a suite stay in the file while skipped.
    pub activated: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Empty for flat suites that have no family level.
    #[serde(default)]
    pub families: Vec<Family>,
}

/// A group of related benchmark files within a suite.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Family {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Regex with named groups extracting knob values from a file name.
    /// Compiled while loading, so an invalid regex fails the load.
    #[serde(default, deserialize_with = "deserialize_regex")]
    pub pattern: Option<Regex>,
    /// Names of the knobs captured by `pattern`.
    #[serde(default)]
    pub knobs: Vec<String>,
}

#[derive(Debug)]
pub enum SuiteConfigError {
    Io { path: PathBuf, source: std::io::Error },
    Parse { path: PathBuf, source: serde_json::Error },
    Invalid { path: PathBuf, message: String },
}

impl fmt::Display for SuiteConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "failed to read suite config {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "failed to parse suite config {}: {source}", path.display())
            }
            Self::Invalid { path, message } => {
                write!(f, "invalid suite config {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for SuiteConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Invalid { .. } => None,
        }
    }
}

impl SuiteConfig {
    /// Reads, parses and validates the suite configuration at `path`, and
    /// checks that every path in it exists.
    pub fn new(path: impl AsRef<Path>) -> Result<Self, SuiteConfigError> {
        let path = path.as_ref();
        let content = fs::read_to_string(path).map_err(|source| SuiteConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut config: Self =
            serde_json::from_str(&content).map_err(|source| SuiteConfigError::Parse {
                path: path.to_path_buf(),
                source,
            })?;
        config
            .validate()
            .map_err(|message| SuiteConfigError::Invalid {
                path: path.to_path_buf(),
                message,
            })?;
        config.resolve_paths(path.parent().unwrap_or(Path::new("")));
        config
            .check_paths()
            .map_err(|message| SuiteConfigError::Invalid {
                path: path.to_path_buf(),
                message,
            })?;
        let active: Vec<&str> = config.activated_suites().map(|s| s.name.as_str()).collect();
        info!(
            "Loaded {}: {} of {} suites activated ({})",
            path.display(),
            active.len(),
            config.suites.len(),
            active.join(", ")
        );
        debug!("suites in {}", config.suites_dir.display());
        Ok(config)
    }

    /// The per-run timeout, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout.map(Duration::from_secs_f64)
    }

    pub fn suite(&self, name: &str) -> Option<&Suite> {
        self.suites.iter().find(|s| s.name == name)
    }

    /// The suites to run.
    pub fn activated_suites(&self) -> impl Iterator<Item = &Suite> {
        self.suites.iter().filter(|s| s.activated)
    }

    /// Makes relative paths relative to `base`. A bare `java` command name
    /// is kept so it is looked up on `PATH`.
    fn resolve_paths(&mut self, base: &Path) {
        if self.java.is_relative() && self.java.components().count() > 1 {
            self.java = base.join(&self.java);
        }
        let paths = [
            &mut self.helium.crate_dir,
            &mut self.helium.target_dir,
            &mut self.silicon.jar,
            &mut self.suites_dir,
        ]
        .into_iter()
        .chain(&mut self.silicon.warm.corpus);
        for p in paths {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
    }

    /// Checks that every configured executable, jar and directory exists.
    /// Helium's target dir is created by cargo if needed.
    fn check_paths(&self) -> Result<(), String> {
        if find_command(&self.java).is_none() {
            return Err(format!("`java`: {} not found", self.java.display()));
        }
        let manifest = self.helium.crate_dir.join("Cargo.toml");
        if !manifest.is_file() {
            return Err(format!("`helium.crate`: {} is not a file", manifest.display()));
        }
        if !self.silicon.jar.is_file() {
            return Err(format!("`silicon.jar`: {} is not a file", self.silicon.jar.display()));
        }
        for dir in &self.silicon.warm.corpus {
            if !dir.is_dir() {
                return Err(format!("`silicon.warm.corpus`: {} is not a directory", dir.display()));
            }
        }
        for suite in self.activated_suites() {
            for (_, dir) in self.suite_dirs(suite) {
                if !dir.is_dir() {
                    return Err(format!("suite `{}`: {} is not a directory", suite.name, dir.display()));
                }
            }
        }
        Ok(())
    }

    /// The directories holding `suite`'s benchmarks, each with its family:
    /// `<suites_dir>/<suite>/<family>` per family, or `(None, <suites_dir>/<suite>)`
    /// for a flat suite.
    pub fn suite_dirs<'a>(&self, suite: &'a Suite) -> Vec<(Option<&'a Family>, PathBuf)> {
        let root = self.suites_dir.join(&suite.name);
        if suite.is_flat() {
            vec![(None, root)]
        } else {
            suite.families.iter().map(|f| (Some(f), root.join(&f.name))).collect()
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.repeat_runs == 0 {
            return Err("`repeat_runs` must be at least 1".into());
        }
        if let Some(t) = self.timeout
            && !(t.is_finite() && t > 0.0)
        {
            return Err(format!("`timeout` must be a positive number of seconds, got {t}"));
        }
        let warm = &self.silicon.warm;
        if warm.corpus.is_empty() {
            return Err("`silicon.warm.corpus` must name at least one directory".into());
        }
        if !(warm.warmup_s.is_finite() && warm.warmup_s >= 0.0) {
            return Err(format!("`silicon.warm.warmup_s` must not be negative, got {}", warm.warmup_s));
        }
        if warm.file_timeout_s == 0 {
            return Err("`silicon.warm.file_timeout_s` must be at least 1".into());
        }
        if let Some(tc) = &self.rustc_toolchain
            && tc.trim().is_empty()
        {
            return Err("`rustc_toolchain` must not be empty; omit it for the default".into());
        }

        let mut suite_names = HashSet::new();
        for suite in &self.suites {
            if suite.name.is_empty() {
                return Err("suite with empty name".into());
            }
            if !suite_names.insert(&suite.name) {
                return Err(format!("duplicate suite `{}`", suite.name));
            }
            let mut family_names = HashSet::new();
            for family in &suite.families {
                if family.name.is_empty() {
                    return Err(format!("family with empty name in suite `{}`", suite.name));
                }
                if !family_names.insert(&family.name) {
                    return Err(format!(
                        "duplicate family `{}` in suite `{}`",
                        family.name, suite.name
                    ));
                }
                family.validate_knobs().map_err(|e| {
                    format!("family `{}` in suite `{}`: {e}", family.name, suite.name)
                })?;
            }
        }
        Ok(())
    }
}

impl Suite {
    pub fn family(&self, name: &str) -> Option<&Family> {
        self.families.iter().find(|f| f.name == name)
    }

    /// Whether the suite has no family level (benchmark files sit directly in the suite).
    pub fn is_flat(&self) -> bool {
        self.families.is_empty()
    }
}

impl Family {
    /// Every knob must be captured by a named group of `pattern`.
    fn validate_knobs(&self) -> Result<(), String> {
        if self.knobs.is_empty() {
            return Ok(());
        }
        let Some(pattern) = &self.pattern else {
            return Err("`knobs` given without a `pattern`".into());
        };
        for knob in &self.knobs {
            if !pattern.capture_names().flatten().any(|name| name == knob) {
                return Err(format!("knob `{knob}` is not a named group in pattern `{pattern}`"));
            }
        }
        Ok(())
    }
}

/// The file `command` runs: a path is taken as is, a bare name is looked up
/// on `PATH` (also with `.exe` on Windows).
fn find_command(command: &Path) -> Option<PathBuf> {
    if command.is_absolute() || command.components().count() > 1 {
        return command.is_file().then(|| command.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(command);
        if candidate.is_file() {
            return Some(candidate);
        }
        let exe = candidate.with_extension(std::env::consts::EXE_EXTENSION);
        (cfg!(windows) && exe.is_file()).then_some(exe)
    })
}

fn deserialize_commit<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    crate::ci::parse_commit(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

fn deserialize_regex<'de, D>(deserializer: D) -> Result<Option<Regex>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(|pattern| Regex::new(&pattern).map_err(serde::de::Error::custom))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    /// A complete config: every required field set.
    fn base() -> Value {
        json!({
            "java": "java",
            "silicon": {
                "jar": "silicon.jar",
                "jvm_args": [],
                "args": [],
                "warm": {"corpus": ["warmup"], "warmup_s": 60, "file_timeout_s": 10},
            },
            "helium": {
                "crate": "helium",
                "target_dir": "helium/target",
                "start_commit": "b81d12363bed9fae54810183b94e353736205456",
            },
            "suites_dir": "suites",
            "repeat_runs": 5,
            "warmup_runs": 1,
            "suites": [],
        })
    }

    fn parse(json: Value) -> Result<SuiteConfig, String> {
        let config: SuiteConfig = serde_json::from_value(json).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    /// [`base`] with `edit` applied.
    fn config(edit: impl FnOnce(&mut Value)) -> Result<SuiteConfig, String> {
        let mut json = base();
        edit(&mut json);
        parse(json)
    }

    fn suites(suites: Value) -> Result<SuiteConfig, String> {
        config(|c| c["suites"] = suites)
    }

    #[test]
    fn parses_example_suite_file() {
        // Parsed without `check_paths`: the example's paths need not exist here.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("suite.example.json");
        let config = parse(serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()).unwrap();

        assert!(config.repeat_runs >= 1);
        assert!(!config.silicon.warm.corpus.is_empty());

        let flat = config.suite("cratesTop100").unwrap();
        assert!(flat.is_flat());
        assert_eq!(flat.tags, ["prusti", "crates"]);

        let depth = config.suite("scaling").unwrap().family("depth").unwrap();
        assert_eq!(depth.knobs, ["depth", "stmts"]);
        let caps = depth.pattern.as_ref().unwrap().captures("depth_d3_m12").unwrap();
        assert_eq!((&caps["depth"], &caps["stmts"]), ("3", "12"));

        let dag = config.suite("marco_benchmark").unwrap().family("DaG").unwrap();
        assert!(dag.pattern.is_none());
        assert!(dag.knobs.is_empty());
    }

    #[test]
    fn parses_ci_suite_file() {
        // Parsed without `check_paths`: the CI machine's paths need not exist here.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("suite.ci.json");
        let config = parse(serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()).unwrap();
        assert!(config.activated_suites().count() > 0);
    }

    #[test]
    #[ignore = "needs runner/suite.local.json and the tools it names"]
    fn loads_local_suite_file() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("suite.local.json");
        SuiteConfig::new(path).unwrap();
    }

    #[test]
    fn optional_fields_default() {
        let config = suites(json!([
            {"name": "s", "activated": true, "families": [{"name": "f"}]},
            {"name": "t", "activated": true},
        ]))
        .unwrap();
        assert_eq!(config.rustc_toolchain, None);
        assert_eq!(config.timeout(), None);
        assert_eq!(config.suites[0].description, None);
        assert!(config.suites[0].tags.is_empty());
        assert!(config.suites[0].families[0].pattern.is_none());
        assert!(config.suites[1].is_flat());
    }

    #[test]
    fn required_fields_have_no_default() {
        for field in ["java", "silicon", "helium", "suites_dir", "repeat_runs", "warmup_runs", "suites"] {
            assert!(config(|c| _ = c.as_object_mut().unwrap().remove(field)).is_err(), "{field}");
        }
        for field in ["jar", "jvm_args", "args", "warm"] {
            assert!(config(|c| _ = c["silicon"].as_object_mut().unwrap().remove(field)).is_err(), "silicon.{field}");
        }
        for field in ["corpus", "warmup_s", "file_timeout_s"] {
            let r = config(|c| _ = c["silicon"]["warm"].as_object_mut().unwrap().remove(field));
            assert!(r.is_err(), "silicon.warm.{field}");
        }
        for field in ["crate", "target_dir", "start_commit"] {
            assert!(config(|c| _ = c["helium"].as_object_mut().unwrap().remove(field)).is_err(), "helium.{field}");
        }
        assert!(suites(json!([{"name": "s"}])).is_err(), "activated");
    }

    #[test]
    fn filters_deactivated_suites() {
        let config = suites(json!([
            {"name": "a", "activated": true},
            {"name": "b", "activated": false},
            {"name": "c", "activated": true},
        ]))
        .unwrap();
        let names: Vec<_> = config.activated_suites().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        assert!(config.suite("b").is_some());
    }

    #[test]
    fn reads_run_settings() {
        let config = config(|c| {
            c["rustc_toolchain"] = json!("nightly-2026-08-19");
            c["java"] = json!("/opt/jdk/bin/java");
            c["repeat_runs"] = json!(3);
            c["warmup_runs"] = json!(0);
            c["timeout"] = json!(2.5);
        })
        .unwrap();
        assert_eq!(config.rustc_toolchain.as_deref(), Some("nightly-2026-08-19"));
        assert_eq!(config.java, Path::new("/opt/jdk/bin/java"));
        assert_eq!(config.repeat_runs, 3);
        assert_eq!(config.warmup_runs, 0);
        assert_eq!(config.timeout(), Some(Duration::from_millis(2500)));
    }

    #[test]
    fn resolves_relative_paths_against_config_dir() {
        let mut config = config(|c| c["helium"]["target_dir"] = json!("../cache")).unwrap();
        config.resolve_paths(Path::new("cfg"));
        assert_eq!(config.java, Path::new("java"));
        assert_eq!(config.helium.crate_dir, Path::new("cfg/helium"));
        assert_eq!(config.helium.target_dir, Path::new("cfg/../cache"));
        assert_eq!(config.silicon.jar, Path::new("cfg/silicon.jar"));
        assert_eq!(config.silicon.warm.corpus, [Path::new("cfg/warmup")]);
        assert_eq!(config.suites_dir, Path::new("cfg/suites"));
    }

    #[test]
    fn rejects_invalid_run_settings() {
        assert!(config(|_| {}).is_ok());
        assert!(config(|c| c["repeat_runs"] = json!(0)).is_err());
        assert!(config(|c| c["timeout"] = json!(0)).is_err());
        assert!(config(|c| c["timeout"] = json!(-1)).is_err());
        assert!(config(|c| c["rustc_toolchain"] = json!("")).is_err());
        assert!(config(|c| c["silicon"]["warm"]["corpus"] = json!([])).is_err());
        assert!(config(|c| c["silicon"]["warm"]["warmup_s"] = json!(-1)).is_err());
        assert!(config(|c| c["silicon"]["warm"]["file_timeout_s"] = json!(0)).is_err());
        assert!(config(|c| c["helium"]["profile"] = json!("dev")).is_err());
        assert!(config(|c| c["helium"]["start_commit"] = json!("b81d123")).is_err());
    }

    #[test]
    fn rejects_invalid_suites() {
        assert!(suites(json!([{"description": "no name", "activated": true}])).is_err());
        assert!(suites(json!([{"name": "s", "activated": true}, {"name": "s", "activated": true}])).is_err());
        let family = |families: Value| suites(json!([{"name": "s", "activated": true, "families": families}]));
        assert!(family(json!([{"name": "f"}, {"name": "f"}])).is_err());
        assert!(family(json!([{"name": "f", "knobs": ["k"]}])).is_err());
        assert!(family(json!([{"name": "f", "pattern": r"x(?P<a>\d+)", "knobs": ["b"]}])).is_err());
        assert!(family(json!([{"name": "f", "pattern": "x(?P<a>[0-9]+"}])).is_err());
        assert!(suites(json!([{"name": "s", "activated": true, "typo": 1}])).is_err());
    }

    #[test]
    fn checks_that_paths_exist() {
        let dir = std::env::temp_dir().join(format!("suite_config_test_{}", std::process::id()));
        fs::create_dir_all(dir.join("helium")).unwrap();
        fs::create_dir_all(dir.join("warmup")).unwrap();
        fs::create_dir_all(dir.join("suites/flat")).unwrap();
        fs::write(dir.join("helium/Cargo.toml"), "").unwrap();
        fs::write(dir.join("silicon.jar"), "").unwrap();
        let java = std::env::current_exe().unwrap();
        let write = |edit: &dyn Fn(&mut Value)| {
            let mut json = base();
            json["java"] = json!(java);
            json["suites"] = json!([{"name": "flat", "activated": true}, {"name": "off", "activated": false}]);
            edit(&mut json);
            fs::write(dir.join("suite.json"), json.to_string()).unwrap();
            SuiteConfig::new(dir.join("suite.json"))
        };
        let invalid = |r: Result<SuiteConfig, SuiteConfigError>| matches!(r, Err(SuiteConfigError::Invalid { .. }));

        let config = write(&|_| {}).unwrap();
        assert_eq!(config.helium.crate_dir, dir.join("helium"));
        assert!(invalid(write(&|c| c["helium"]["crate"] = json!("missing"))));
        assert!(invalid(write(&|c| c["silicon"]["jar"] = json!("missing.jar"))));
        assert!(invalid(write(&|c| c["silicon"]["warm"]["corpus"] = json!(["missing"]))));
        assert!(invalid(write(&|c| c["java"] = json!("no/such/java"))));
        assert!(invalid(write(&|c| c["suites"] = json!([{"name": "missing", "activated": true}]))));
        // A deactivated suite's folder need not exist.
        assert!(write(&|c| c["suites"] = json!([{"name": "missing", "activated": false}])).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_commands() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(find_command(&exe), Some(exe.clone()));
        assert_eq!(find_command(Path::new("no/such/binary")), None);
        assert_eq!(find_command(Path::new("no-such-binary-on-path")), None);
    }

    #[test]
    fn missing_file_is_io_error() {
        assert!(matches!(
            SuiteConfig::new("does/not/exist.json"),
            Err(SuiteConfigError::Io { .. })
        ));
    }
}
