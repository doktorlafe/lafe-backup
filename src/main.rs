use std::env;
use std::fs::{self, File};
use std::io::{self, BufWriter, IsTerminal, Write};
use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::write::GzEncoder;
use flate2::Compression;

/// English unless Czech is asked for: `LAFE_BACKUP_LANG=cs`, or a Czech locale
/// in `LC_ALL` / `LC_MESSAGES` / `LANG` (first one set wins, as in gettext).
fn czech() -> bool {
    static CZECH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CZECH.get_or_init(|| {
        if let Some(lang) = env::var_os("LAFE_BACKUP_LANG").filter(|v| !v.is_empty()) {
            return lang.to_string_lossy().starts_with("cs");
        }
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|k| env::var(k).ok().filter(|v| !v.is_empty()))
            .is_some_and(|v| v.starts_with("cs"))
    })
}

/// `tr!("English", "Česky")` – a `&'static str` in the active language.
macro_rules! tr {
    ($en:expr, $cs:expr) => {
        if $crate::czech() { $cs } else { $en }
    };
}

/// `trf!("English {x}", "Česky {x}", args...)` – `format!` in the active language.
macro_rules! trf {
    ($en:literal, $cs:literal $(, $arg:expr)* $(,)?) => {
        if $crate::czech() { format!($cs $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}

mod tui;

const USAGE_EN: &str = "\
lafe-backup - packs the configured folders into a .tar.gz in the destination folder and prunes old backups

Usage:
  lafe-backup                      interactive setup in the terminal
  lafe-backup add <path>...        add folders/files to back up
  lafe-backup remove <path>...     stop backing them up
  lafe-backup dest <folder>        set where archives are stored
  lafe-backup exclude <name>...    skip files/folders with this name
  lafe-backup unexclude <name>...  stop skipping them
  lafe-backup keep <n>             how many recent archives to keep (0 = never delete)
  lafe-backup name <name>          archive prefix -> <name>-YYYYMMDD-HHMMSS.tar.gz
  lafe-backup schedule <when>      how often to back up: daily 03:00, 6h, 5m, 30s, hourly,
                                   Mon 02:30, weekly, off (or any systemd OnCalendar)
  lafe-backup telegram <chat> <file>  report every run to a Telegram chat; the file
                                   holds the bot token (keep it chmod 600)
  lafe-backup telegram test | off  send a test message | stop reporting
  lafe-backup notify always|failure  report every run or only failures
  lafe-backup show | list          print the current settings
  lafe-backup run [--dry-run]      run a backup (--dry-run only lists what would be backed up)

Settings live in ~/.config/lafe-backup/config, or /etc/lafe-backup/config once it
exists (LAFE_BACKUP_CONFIG picks another path).
System folders: `sudo lafe-backup ...` uses the same settings, and schedule then
enables a system timer so backups run as root.
Symlinks are stored as symlinks (not followed).
The interface is in English; set LAFE_BACKUP_LANG=cs (or a Czech locale) for Czech.";

const USAGE_CS: &str = "\
lafe-backup - zabalí nastavené složky do .tar.gz v cílové složce a smaže staré zálohy

Použití:
  lafe-backup                      interaktivní nastavení v terminálu
  lafe-backup add <cesta>...       přidat složky/soubory k zálohování
  lafe-backup remove <cesta>...    odebrat je ze zálohování
  lafe-backup dest <složka>        nastavit, kam se archivy ukládají
  lafe-backup exclude <jméno>...   přeskakovat soubory/složky s tímto jménem
  lafe-backup unexclude <jméno>... přestat je přeskakovat
  lafe-backup keep <n>             kolik posledních archivů ponechat (0 = nemazat)
  lafe-backup name <jméno>         prefix archivu -> <jméno>-RRRRMMDD-HHMMSS.tar.gz
  lafe-backup schedule <kdy>       jak často zálohovat: daily 03:00, 6h, 5m, 30s, hourly,
                                   Mon 02:30, weekly, off (nebo systemd OnCalendar)
  lafe-backup telegram <chat> <soubor>  hlásit každý běh do chatu na Telegramu; soubor
                                   obsahuje token bota (drž ho chmod 600)
  lafe-backup telegram test | off  poslat zkušební zprávu | přestat hlásit
  lafe-backup notify always|failure  hlásit každý běh, nebo jen chyby
  lafe-backup show | list          vypsat aktuální nastavení
  lafe-backup run [--dry-run]      provést zálohu (--dry-run jen vypíše, co by se zálohovalo)

Nastavení je v ~/.config/lafe-backup/config (jinou cestu určí LAFE_BACKUP_CONFIG).
Systémové složky: `sudo lafe-backup ...` pracuje se stejným nastavením a příkaz
schedule pak zapne systémový timer, takže zálohy běží jako root.
Symlinky se ukládají jako symlinky (nenásledují se).";

// Deliberately not `lafe-backup.*`: that name is common enough to clash with
// units of other backup tools on the same machine.
const SERVICE: &str = "lafe-backup-archiv.service";
const TIMER: &str = "lafe-backup-archiv.timer";
const LEGACY_SERVICE: &str = "lafe-backup.service";
const LEGACY_TIMER: &str = "lafe-backup.timer";

/// Units we generate carry this in their Description; anything else is never
/// overwritten or removed.
fn is_our_unit(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| {
        t.lines()
            .any(|l| l.starts_with("Description=") && l.contains("lafe-backup"))
    })
}

fn ensure_ours(path: &Path) -> Result<(), String> {
    if path.exists() && !is_our_unit(path) {
        return Err(trf!(
            "{} already exists and was not created by lafe-backup; not overwriting it",
            "{} už existuje a nepatří lafe-backup, nepřepisuji ho",
            path.display()
        ));
    }
    Ok(())
}
const SYSTEM_UNITS: &str = "/etc/systemd/system";

struct Config {
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
    name: String,
    keep: usize,
    excludes: Vec<String>,
    /// Set automatically by `dest` when the destination lives on a mounted filesystem.
    require_mount: Option<PathBuf>,
    /// Telegram chat that gets a message after `run`.
    telegram_chat: Option<String>,
    /// File holding the bot token; kept out of the config, which anyone may read.
    telegram_token_file: Option<PathBuf>,
    /// Only report failed backups.
    notify_failures_only: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            sources: Vec::new(),
            dest: None,
            name: String::from("backup"),
            keep: 14,
            excludes: Vec::new(),
            require_mount: None,
            telegram_chat: None,
            telegram_token_file: None,
            notify_failures_only: false,
        }
    }
}

#[derive(Default)]
struct Stats {
    files: u64,
    bytes: u64,
    skipped: u64,
    /// Permission-denied skips, counted per directory so a single unreadable
    /// folder does not flood the output with one line per file.
    denied: std::collections::BTreeMap<PathBuf, u64>,
    /// Sockets, FIFOs and device nodes, counted per directory like `denied`.
    special: std::collections::BTreeMap<PathBuf, u64>,
}

impl Stats {
    fn report_denied(&self) {
        report_group(
            &self.denied,
            tr!("for lack of permissions", "kvůli chybějícím právům"),
            (!is_root()).then_some(tr!(
                "run through sudo to include them, or skip them: lafe-backup exclude <name>",
                "pro jejich zálohu spusť přes sudo, nebo je vyřaď: lafe-backup exclude <název>"
            )),
        );
        report_group(
            &self.special,
            tr!(
                "– sockets, pipes and devices (not stored in archives)",
                "– sockety, roury a zařízení (do archivu se neukládají)"
            ),
            None,
        );
    }
}

fn report_group(
    group: &std::collections::BTreeMap<PathBuf, u64>,
    what: &str,
    hint: Option<&str>,
) {
    if group.is_empty() {
        return;
    }
    let total: u64 = group.values().sum();
    eprintln!("{}", trf!("warning: {total} items skipped {what}:", "varování: {total} položek přeskočeno {what}:"));
    for (dir, n) in group {
        eprintln!("  {} ({n})", dir.display());
    }
    if let Some(hint) = hint {
        eprintln!("  -> {hint}");
    }
}

fn is_root() -> bool {
    fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

/// The user who ran us through sudo.
struct Invoker {
    name: String,
    uid: u32,
    gid: u32,
    home: PathBuf,
}

fn invoker() -> Option<Invoker> {
    if !is_root() {
        return None;
    }
    let uid = env::var("SUDO_UID").ok()?;
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 6 || f[2] != uid {
            return None;
        }
        Some(Invoker {
            name: f[0].to_string(),
            uid: f[2].parse().ok()?,
            gid: f[3].parse().ok()?,
            home: PathBuf::from(f[5]),
        })
    })
}

/// Under sudo this is the invoking user's directory, so both share one config.
fn config_home() -> Result<PathBuf, String> {
    if let Some(dir) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(inv) = invoker() {
        return Ok(inv.home.join(".config"));
    }
    Ok(PathBuf::from(env::var_os("HOME").ok_or(tr!("HOME is not set", "není nastaveno HOME"))?).join(".config"))
}

/// Config shared by everyone once it exists. Only root may change it, which is
/// what a root timer needs: otherwise a normal user could make root archive
/// any file and store it anywhere.
const SYSTEM_CONFIG: &str = "/etc/lafe-backup/config";

fn config_path() -> Result<PathBuf, String> {
    if let Some(p) = env::var_os("LAFE_BACKUP_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    if Path::new(SYSTEM_CONFIG).exists() {
        return Ok(PathBuf::from(SYSTEM_CONFIG));
    }
    Ok(config_home()?.join("lafe-backup").join("config"))
}

/// The root timer gets its own root-owned copy of the config in use.
fn system_config() -> Result<PathBuf, String> {
    let target = Path::new(SYSTEM_CONFIG);
    let current = config_path()?;
    if current != target {
        let text = fs::read_to_string(&current)
            .map_err(|e| trf!("cannot read {}: {e}", "nelze číst {}: {e}", current.display()))?;
        let dir = target.parent().unwrap_or(Path::new("/"));
        let write = || -> io::Result<()> {
            fs::create_dir_all(dir)?;
            fs::write(target, text)?;
            chown(dir, Some(0), Some(0))?;
            chown(target, Some(0), Some(0))?;
            fs::set_permissions(target, fs::Permissions::from_mode(0o644))
        };
        write().map_err(|e| trf!("cannot write {SYSTEM_CONFIG}: {e}", "nelze zapsat {SYSTEM_CONFIG}: {e}"))?;
        println!("{}", trf!("settings copied to {SYSTEM_CONFIG} (change them with sudo from now on)", "nastavení zkopírováno do {SYSTEM_CONFIG} (dál se mění přes sudo)"));
    }
    Ok(target.to_path_buf())
}

fn parse_keep(v: &str) -> Result<usize, String> {
    v.parse().map_err(|_| trf!("invalid number of archives: {v}", "neplatný počet archivů: {v}"))
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['/', '\n']) {
        return Err(trf!("invalid name: {name:?}", "neplatné jméno: {name:?}"));
    }
    Ok(())
}

/// The config is a list of `key=value` lines; `source` and `exclude` may repeat.
fn load_config(path: &Path) -> Result<Config, String> {
    let mut cfg = Config::default();
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cfg),
        Err(e) => return Err(trf!("cannot read {}: {e}", "nelze číst {}: {e}", path.display())),
    };
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("{}:{}: {why}", path.display(), i + 1);
        let (key, value) = line.split_once('=').ok_or_else(|| bad(tr!("missing '='", "chybí '='")))?;
        match key {
            "source" => cfg.sources.push(PathBuf::from(value)),
            "dest" => cfg.dest = Some(PathBuf::from(value)),
            "name" => cfg.name = value.to_string(),
            "keep" => cfg.keep = parse_keep(value).map_err(|e| bad(&e))?,
            "exclude" => cfg.excludes.push(value.to_string()),
            "require_mount" => cfg.require_mount = Some(PathBuf::from(value)),
            "telegram_chat" => cfg.telegram_chat = Some(value.to_string()),
            "telegram_token_file" => cfg.telegram_token_file = Some(PathBuf::from(value)),
            "notify" => cfg.notify_failures_only = parse_notify(value).map_err(|e| bad(&e))?,
            _ => return Err(bad(&trf!("unknown key {key:?}", "neznámý klíč {key:?}"))),
        }
    }
    check_name(&cfg.name)?;
    Ok(cfg)
}

fn save_config(path: &Path, cfg: &Config) -> Result<(), String> {
    let mut text = String::new();
    if let Some(dest) = &cfg.dest {
        text += &format!("dest={}\n", dest.display());
    }
    if let Some(mp) = &cfg.require_mount {
        text += &format!("require_mount={}\n", mp.display());
    }
    text += &format!("name={}\nkeep={}\n", cfg.name, cfg.keep);
    for src in &cfg.sources {
        text += &format!("source={}\n", src.display());
    }
    for ex in &cfg.excludes {
        text += &format!("exclude={ex}\n");
    }
    if let Some(chat) = &cfg.telegram_chat {
        text += &format!("telegram_chat={chat}\n");
    }
    if let Some(file) = &cfg.telegram_token_file {
        text += &format!("telegram_token_file={}\n", file.display());
    }
    if cfg.notify_failures_only {
        text += "notify=failure\n";
    }
    let write = || -> io::Result<()> {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
        if let Some(dir) = dir {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, &text)?;
        fs::rename(&tmp, path)?;
        // Written through sudo: keep the config editable by its owner.
        if let Some(inv) = invoker().filter(|inv| path.starts_with(&inv.home)) {
            for p in dir.into_iter().chain([path]) {
                chown(p, Some(inv.uid), Some(inv.gid))?;
            }
        }
        Ok(())
    };
    write().map_err(|e| {
        let hint = match path.starts_with("/etc") && !is_root() {
            true => tr!(" (settings in /etc are changed with sudo)", " (nastavení v /etc se mění přes sudo)"),
            false => "",
        };
        trf!("cannot write {}: {e}{hint}", "nelze zapsat {}: {e}{hint}", path.display())
    })
}

/// Absolute path without `.` components or a trailing slash; symlinks are kept.
fn absolute(arg: &str) -> Result<PathBuf, String> {
    if arg.contains('\n') {
        return Err(trf!("a path must not contain a newline: {arg:?}", "cesta nesmí obsahovat nový řádek: {arg:?}"));
    }
    let abs = std::path::absolute(arg).map_err(|e| trf!("invalid path {arg:?}: {e}", "neplatná cesta {arg:?}: {e}"))?;
    Ok(abs.components().collect())
}

fn mountpoints() -> io::Result<Vec<PathBuf>> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(PathBuf::from)
        .collect())
}

/// Without this check an unmounted storage box would silently fill the local disk.
fn is_mountpoint(path: &Path) -> io::Result<bool> {
    let path = fs::canonicalize(path)?;
    Ok(mountpoints()?.contains(&path))
}

/// The non-root filesystem `path` lives on, if any. `path` need not exist yet.
fn mount_of(path: &Path) -> Option<PathBuf> {
    let existing = path.ancestors().find_map(|a| fs::canonicalize(a).ok())?;
    mountpoints()
        .ok()?
        .into_iter()
        .filter(|mp| existing.starts_with(mp) && mp != Path::new("/"))
        .max_by_key(|mp| mp.as_os_str().len())
}

/// UTC timestamp as YYYYMMDD-HHMMSS.
fn timestamp(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

struct Walker<'a, W: Write> {
    cfg: &'a Config,
    dest: &'a Path,
    /// `None` in dry-run mode.
    tar: Option<tar::Builder<W>>,
    stats: Stats,
}

impl<W: Write> Walker<'_, W> {
    fn skip_io(&mut self, path: &Path, err: &io::Error, is_dir: bool) {
        if err.kind() == io::ErrorKind::PermissionDenied {
            let key = if is_dir { path } else { path.parent().unwrap_or(path) };
            *self.stats.denied.entry(key.to_path_buf()).or_default() += 1;
            self.stats.skipped += 1;
        } else {
            self.skip(path, err);
        }
    }

    fn skip(&mut self, path: &Path, why: &dyn std::fmt::Display) {
        eprintln!("{}", trf!("warning: skipping {}: {why}", "varování: přeskakuji {}: {why}", path.display()));
        self.stats.skipped += 1;
    }

    /// Errors returned from here mean the archive itself is broken; problems
    /// with a single source entry are reported via `skip` instead.
    fn add(&mut self, path: &Path) -> io::Result<()> {
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| self.cfg.excludes.iter().any(|e| e == n))
        {
            return Ok(());
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.skip_io(path, &e, false);
                return Ok(());
            }
        };
        // Stored like GNU tar does it: absolute path without the leading slash.
        let name = path.strip_prefix("/").unwrap_or(path);
        let ftype = meta.file_type();

        if ftype.is_dir() {
            if path == self.dest {
                return Ok(());
            }
            let mut children = match fs::read_dir(path) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .collect::<Vec<_>>(),
                Err(e) => {
                    self.skip_io(path, &e, true);
                    return Ok(());
                }
            };
            children.sort();
            if let Some(tar) = &mut self.tar {
                tar.append_path_with_name(path, name)?;
            }
            for child in children {
                self.add(&child)?;
            }
        } else if ftype.is_file() {
            // Opened here so that an unreadable file is skipped before
            // anything is written into the archive.
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    self.skip_io(path, &e, false);
                    return Ok(());
                }
            };
            match &mut self.tar {
                Some(tar) => tar.append_file(name, &mut file)?,
                None => println!("{}", path.display()),
            }
            self.stats.files += 1;
            self.stats.bytes += meta.len();
        } else if ftype.is_symlink() {
            match &mut self.tar {
                Some(tar) => tar.append_path_with_name(path, name)?,
                None => println!("{}", path.display()),
            }
            self.stats.files += 1;
        } else {
            let dir = path.parent().unwrap_or(path).to_path_buf();
            *self.stats.special.entry(dir).or_default() += 1;
            self.stats.skipped += 1;
        }
        Ok(())
    }
}

/// Archives of this backup set, oldest first.
fn existing_archives(cfg: &Config, dest: &Path) -> io::Result<Vec<PathBuf>> {
    let prefix = format!("{}-", cfg.name);
    let mut found = Vec::new();
    for entry in fs::read_dir(dest)? {
        let path = entry?.path();
        let is_ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(&prefix)?.strip_suffix(".tar.gz"))
            .is_some_and(|ts| {
                ts.len() == 15
                    && ts
                        .bytes()
                        .enumerate()
                        .all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
            });
        if is_ours {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Leftovers of runs that were killed (reboot, OOM) before they could clean up.
/// Only files older than a day are removed so a concurrent run is left alone.
fn remove_stale_partials(cfg: &Config, dest: &Path) {
    let prefix = format!("{}-", cfg.name);
    let Ok(entries) = fs::read_dir(dest) else { return };
    for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
        let ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".tar.gz.partial"));
        let old = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 86_400);
        if ours && old && fs::remove_file(&path).is_ok() {
            println!("{}", trf!("deleted unfinished file {}", "smazán nedokončený soubor {}", path.display()));
        }
    }
}

fn prune(cfg: &Config, dest: &Path) -> io::Result<()> {
    if cfg.keep == 0 {
        return Ok(());
    }
    let archives = existing_archives(cfg, dest)?;
    let excess = archives.len().saturating_sub(cfg.keep);
    for old in &archives[..excess] {
        fs::remove_file(old)?;
        println!("{}", trf!("deleted old backup {}", "smazána stará záloha {}", old.display()));
    }
    Ok(())
}

/// The timer is a system unit once root has scheduled it, a user unit otherwise.
fn system_timer() -> bool {
    is_root() || Path::new(SYSTEM_UNITS).join(TIMER).exists()
}

fn unit_dir() -> Result<PathBuf, String> {
    if system_timer() {
        return Ok(PathBuf::from(SYSTEM_UNITS));
    }
    Ok(config_home()?.join("systemd").join("user"))
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let scope: &[&str] = if system_timer() { &[] } else { &["--user"] };
    let out = Command::new("systemctl")
        .args(scope)
        .args(args)
        .output()
        .map_err(|e| trf!("cannot run systemctl: {e}", "nelze spustit systemctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(trf!(
        "systemctl {} failed: {}",
        "systemctl {} selhalo: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Turns `6h`, `5m`, `30s` or `daily 03:00` into a systemd calendar expression.
/// Anything else (`hourly`, `Mon 02:30`, `*-*-01 04:00`) already is one.
fn calendar_expr(input: &str) -> Result<String, String> {
    if input.contains('\n') {
        return Err(tr!("the schedule must not contain a newline", "četnost nesmí obsahovat nový řádek").into());
    }
    let count = |unit: &str| input.strip_suffix(unit).and_then(|n| n.parse::<u32>().ok());
    if let Some(n) = count("s") {
        return match n {
            1..=59 => Ok(format!("*:*:0/{n}")),
            _ => Err(tr!("an interval in seconds must be 1s to 59s (otherwise 1m)", "interval v sekundách musí být 1s až 59s (jinak 1m)").into()),
        };
    }
    if let Some(n) = count("min").or_else(|| count("m")) {
        return match n {
            1..=59 => Ok(format!("*:0/{n}:00")),
            _ => Err(tr!("an interval in minutes must be 1m to 59m (otherwise hourly)", "interval v minutách musí být 1m až 59m (jinak hourly)").into()),
        };
    }
    if let Some(n) = input.strip_suffix('h').and_then(|n| n.parse::<u32>().ok()) {
        return match n {
            1..=23 => Ok(format!("0/{n}:00:00")),
            _ => Err(tr!("an interval in hours must be 1h to 23h (otherwise daily)", "interval v hodinách musí být 1h až 23h (jinak daily)").into()),
        };
    }
    Ok(match input.strip_prefix("daily ") {
        Some(time) => time.trim().to_string(),
        None => input.to_string(),
    })
}

/// Validates `expr` with systemd and returns when it would fire next.
fn next_elapse(expr: &str) -> Result<String, String> {
    let out = Command::new("systemd-analyze")
        .args(["calendar", expr])
        .output()
        .map_err(|e| trf!("cannot run systemd-analyze: {e}", "nelze spustit systemd-analyze: {e}"))?;
    if !out.status.success() {
        return Err(trf!("invalid schedule: {expr:?}", "neplatná četnost: {expr:?}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().strip_prefix("Next elapse: "))
        .unwrap_or("?")
        .to_string())
}

/// The schedule lives in the systemd user timer, which is generated here.
fn set_schedule(input: &str) -> Result<String, String> {
    if !is_root() && system_timer() {
        return Err(tr!("backups are run by the system timer: use sudo lafe-backup schedule", "zálohy spouští systémový timer: použijte sudo lafe-backup schedule").into());
    }
    let dir = unit_dir()?;
    let timer = dir.join(TIMER);
    ensure_ours(&timer)?;
    ensure_ours(&dir.join(SERVICE))?;
    let io_err = |p: &Path, e: io::Error| trf!("cannot write {}: {e}", "nelze zapsat {}: {e}", p.display());

    // Older versions used `lafe-backup.{service,timer}`; drop those units so
    // backups do not run twice. Units of other tools with that name stay.
    let legacy_timer = dir.join(LEGACY_TIMER);
    if is_our_unit(&legacy_timer) {
        systemctl(&["disable", "--now", LEGACY_TIMER])?;
        fs::remove_file(&legacy_timer).map_err(|e| io_err(&legacy_timer, e))?;
    }
    let legacy_service = dir.join(LEGACY_SERVICE);
    if is_our_unit(&legacy_service) {
        fs::remove_file(&legacy_service).map_err(|e| io_err(&legacy_service, e))?;
    }

    // The system timer replaces the invoking user's own one.
    if let Some(inv) = invoker() {
        let own = inv.home.join(".config/systemd/user").join(TIMER);
        if own.exists() {
            let machine = format!("{}@", inv.name);
            let out = Command::new("systemctl")
                .args(["--user", "-M", &machine, "disable", "--now", TIMER])
                .output()
                .map_err(|e| trf!("cannot run systemctl: {e}", "nelze spustit systemctl: {e}"))?;
            if !out.status.success() {
                return Err(trf!(
                    "cannot disable the timer of user {}: {}",
                    "nelze vypnout timer uživatele {}: {}",
                    inv.name,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            fs::remove_file(&own).map_err(|e| io_err(&own, e))?;
        }
    }

    if input == "off" {
        if timer.exists() {
            systemctl(&["disable", "--now", TIMER])?;
            fs::remove_file(&timer).map_err(|e| io_err(&timer, e))?;
            systemctl(&["daemon-reload"])?;
        }
        return Ok(tr!("automatic backups turned off", "automatické zálohy vypnuty").into());
    }

    let expr = calendar_expr(input)?;
    let next = next_elapse(&expr)?;
    fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
    let service = dir.join(SERVICE);
    // Rewritten every time so the unit follows the binary that scheduled it.
    {
        let exe = env::current_exe().map_err(|e| trf!("cannot find the path of this program: {e}", "nelze zjistit cestu k programu: {e}"))?;
        // A root timer must not run a binary that a normal user can replace.
        if is_root() {
            let writable_by_others = exe.ancestors().any(|p| {
                fs::metadata(p).map_or(true, |m| m.uid() != 0 || m.mode() & 0o022 != 0)
            });
            if writable_by_others {
                return Err(trf!(
                    "{} is not owned by root; install a copy with 'sh install.sh --system'",
                    "{} nepatří rootovi; nainstalujte kopii přes 'sh install.sh --system'",
                    exe.display()
                ));
            }
        }
        // Root has no config of its own, so the unit names the one in use.
        let config = match is_root() {
            true => format!("Environment=\"LAFE_BACKUP_CONFIG={}\"\n", system_config()?.display()),
            false => String::new(),
        };
        let unit = format!(
            "[Unit]\nDescription=lafe-backup archive (settings: lafe-backup show)\n\n\
             [Service]\nType=oneshot\nNice=10\n{config}ExecStart=\"{}\" run\n",
            exe.display()
        );
        fs::write(&service, unit).map_err(|e| io_err(&service, e))?;
    }
    // Intervals under an hour must fire on time: no jitter, no coalescing.
    let timing = if expr.starts_with("*:") {
        "AccuracySec=1s"
    } else {
        "RandomizedDelaySec=10min"
    };
    let unit = format!(
        "[Unit]\nDescription=Automatic lafe-backup archive\n\n\
         [Timer]\nOnCalendar={expr}\n{timing}\nPersistent=true\n\n\
         [Install]\nWantedBy=timers.target\n"
    );
    fs::write(&timer, unit).map_err(|e| io_err(&timer, e))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", TIMER])?;
    systemctl(&["restart", TIMER])?;
    Ok(trf!("schedule: {expr} (next run {next})", "četnost: {expr} (další běh {next})"))
}

/// The calendar expression of the installed timer, if there is one.
fn current_schedule() -> Option<String> {
    let timer = unit_dir().ok()?.join(TIMER);
    let text = fs::read_to_string(timer).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("OnCalendar="))
        .map(str::to_string)
}

/// The invoking user's own timer, while no system timer has replaced it.
fn invoker_schedule() -> Option<(String, String)> {
    let inv = invoker()?;
    if Path::new(SYSTEM_UNITS).join(TIMER).exists() {
        return None;
    }
    let text = fs::read_to_string(inv.home.join(".config/systemd/user").join(TIMER)).ok()?;
    let expr = text.lines().find_map(|l| l.strip_prefix("OnCalendar="))?;
    Some((expr.to_string(), inv.name))
}

fn schedule_summary() -> String {
    if let Some((expr, user)) = invoker_schedule() {
        return trf!("{expr} (timer of user {user}, runs without root)", "{expr} (timer uživatele {user}, běží bez práv roota)");
    }
    match current_schedule() {
        None => tr!("off", "vypnuto").into(),
        Some(expr) if systemctl(&["is-enabled", "--quiet", TIMER]).is_ok() => expr,
        Some(expr) => trf!("{expr} (timer is not enabled!)", "{expr} (timer není zapnutý!)"),
    }
}

fn show(path: &Path, cfg: &Config) {
    let label = |en: &str, cs: &str| format!("{:<14}", format!("{}:", tr!(en, cs)));
    println!("{}{}", label("Settings", "Nastavení"), path.display());
    let dest = cfg.dest.as_ref().map_or_else(
        || tr!("(not set)", "(nenastaveno)").to_string(),
        |d| d.display().to_string(),
    );
    println!("{}{dest}", label("Destination", "Cíl"));
    if let Some(mp) = &cfg.require_mount {
        println!("{}{}", label("Mount", "Mount"), mp.display());
    }
    println!("{}{}", label("Name", "Jméno"), cfg.name);
    let keep = match cfg.keep {
        0 => tr!("all", "vše").to_string(),
        n => trf!("last {n}", "posledních {n}"),
    };
    println!("{}{keep}", label("Keep", "Ponechat"));
    println!("{}{}", label("Schedule", "Četnost"), schedule_summary());
    if !cfg.excludes.is_empty() {
        println!("{}{}", label("Exclude", "Vynechat"), cfg.excludes.join(", "));
    }
    let telegram = match (&cfg.telegram_chat, &cfg.telegram_token_file) {
        (Some(chat), Some(_)) if cfg.notify_failures_only => {
            trf!("chat {chat}, failures only", "chat {chat}, jen chyby")
        }
        (Some(chat), Some(_)) => trf!("chat {chat}, every run", "chat {chat}, každý běh"),
        _ => tr!("off", "vypnuto").to_string(),
    };
    println!("{}{telegram}", label("Telegram", "Telegram"));
    println!("{}", tr!("Sources:", "Zdroje:"));
    for src in &cfg.sources {
        let missing = fs::symlink_metadata(src).is_err();
        let note = if missing { tr!("  (does not exist!)", "  (neexistuje!)") } else { "" };
        println!("  {}{note}", src.display());
    }
    if cfg.sources.is_empty() {
        println!("  {}", tr!("(none)", "(žádné)"));
    }
}

fn backup(cfg: &Config, dry_run: bool) -> Result<String, String> {
    let dest = cfg
        .dest
        .as_deref()
        .ok_or(tr!("no destination set (lafe-backup dest <folder>)", "není nastaven cíl (lafe-backup dest <složka>)"))?;
    if cfg.sources.is_empty() {
        return Err(tr!("nothing to back up (lafe-backup add <path>)", "není co zálohovat (lafe-backup add <cesta>)").into());
    }

    if let Some(mp) = &cfg.require_mount {
        match is_mountpoint(mp) {
            Ok(true) => {}
            Ok(false) => return Err(trf!("{} is not mounted", "{} není připojeno", mp.display())),
            Err(e) => return Err(trf!("cannot check whether {} is mounted: {e}", "nelze ověřit připojení {}: {e}", mp.display())),
        }
    }

    if dry_run {
        let mut walker = Walker::<io::Sink> {
            cfg,
            dest,
            tar: None,
            stats: Stats::default(),
        };
        for src in &cfg.sources {
            walker.add(src).map_err(|e| e.to_string())?;
        }
        let s = walker.stats;
        s.report_denied();
        let summary = trf!(
            "dry run: {} items, {}, {} skipped",
            "dry-run: {} položek, {}, přeskočeno {}",
            s.files,
            human(s.bytes),
            s.skipped
        );
        println!("{summary}");
        return Ok(summary);
    }

    fs::create_dir_all(dest).map_err(|e| trf!("cannot create {}: {e}", "nelze vytvořit {}: {e}", dest.display()))?;
    remove_stale_partials(cfg, dest);
    let file_name = format!("{}-{}.tar.gz", cfg.name, timestamp(SystemTime::now()));
    let final_path = dest.join(&file_name);
    let partial_path = dest.join(format!("{file_name}.partial"));

    let write = || -> io::Result<Stats> {
        let out = BufWriter::new(File::create(&partial_path)?);
        let mut tar = tar::Builder::new(GzEncoder::new(out, Compression::default()));
        tar.follow_symlinks(false);
        let mut walker = Walker {
            cfg,
            dest,
            tar: Some(tar),
            stats: Stats::default(),
        };
        for src in &cfg.sources {
            walker.add(src)?;
        }
        let Some(tar) = walker.tar else { unreachable!() };
        let out = tar.into_inner()?.finish()?;
        let file = out.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        fs::rename(&partial_path, &final_path)?;
        Ok(walker.stats)
    };

    let stats = write().map_err(|e| {
        let _ = fs::remove_file(&partial_path);
        trf!("writing {} failed: {e}", "zápis {} selhal: {e}", final_path.display())
    })?;
    if stats.files == 0 {
        let _ = fs::remove_file(&final_path);
        return Err(tr!("nothing was backed up (no source is readable)", "nic nebylo zazálohováno (žádný zdroj není čitelný)").into());
    }

    stats.report_denied();
    let size = fs::metadata(&final_path).map_or(0, |m| m.len());
    let summary = trf!(
        "done: {} ({} items, {} -> {}, {} skipped)",
        "hotovo: {} ({} položek, {} -> {}, přeskočeno {})",
        final_path.display(),
        stats.files,
        human(stats.bytes),
        human(size),
        stats.skipped
    );
    println!("{summary}");

    prune(cfg, dest).map_err(|e| trf!("deleting old backups failed: {e}", "mazání starých záloh selhalo: {e}"))?;
    Ok(summary)
}

fn parse_notify(v: &str) -> Result<bool, String> {
    match v {
        "always" => Ok(false),
        "failure" => Ok(true),
        _ => Err(trf!("notify must be always or failure, not {v:?}", "notify musí být always nebo failure, ne {v:?}")),
    }
}

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname").map_or_else(|_| "?".into(), |h| h.trim().to_string())
}

/// Sends `text` through the Telegram Bot API with curl. The token goes to curl
/// on stdin so it never shows up in the process list.
fn telegram_send(cfg: &Config, text: &str) -> Result<(), String> {
    let (Some(chat), Some(file)) = (&cfg.telegram_chat, &cfg.telegram_token_file) else {
        return Err(tr!(
            "Telegram is not set up (lafe-backup telegram <chat_id> <token_file>)",
            "Telegram není nastavený (lafe-backup telegram <chat_id> <soubor_s_tokenem>)"
        )
        .into());
    };
    let meta = fs::metadata(file).map_err(|e| trf!("cannot read {}: {e}", "nelze číst {}: {e}", file.display()))?;
    if meta.mode() & 0o077 != 0 {
        eprintln!(
            "{}",
            trf!(
                "warning: {} is readable by other users, run: chmod 600 {}",
                "varování: {} mohou číst i ostatní uživatelé, spusť: chmod 600 {}",
                file.display(),
                file.display()
            )
        );
    }
    let token = fs::read_to_string(file)
        .map_err(|e| trf!("cannot read {}: {e}", "nelze číst {}: {e}", file.display()))?;
    let token = token.trim().trim_start_matches("TG_TOKEN=").trim();
    if token.is_empty() || token.contains(['"', '\n', '\\']) {
        return Err(trf!("{} does not contain a valid bot token", "{} neobsahuje platný token bota", file.display()));
    }
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "20", "-K", "-"])
        .args(["--data-urlencode", &format!("chat_id={chat}")])
        .args(["--data-urlencode", &format!("text={text}")])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| trf!("cannot run curl: {e}", "nelze spustit curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "url = \"https://api.telegram.org/bot{token}/sendMessage\"");
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let body = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && body.contains("\"ok\":true") {
        return Ok(());
    }
    // Telegram's own description, never the URL (it contains the token).
    let why = body
        .split("\"description\":\"")
        .nth(1)
        .and_then(|d| d.split('"').next())
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().replace(token, "***"));
    Err(trf!("Telegram message not sent: {why}", "zpráva na Telegram neodešla: {why}"))
}

/// Reports a finished `run`; a failed message never changes the backup result.
fn notify(cfg: &Config, result: &Result<String, String>) {
    if cfg.telegram_chat.is_none() || (result.is_ok() && cfg.notify_failures_only) {
        return;
    }
    let host = hostname();
    let text = match result {
        Ok(summary) => trf!("✅ lafe-backup on {host}: backup OK\n{summary}", "✅ lafe-backup na {host}: záloha OK\n{summary}"),
        Err(e) => trf!("❌ lafe-backup on {host}: backup FAILED\n{e}", "❌ lafe-backup na {host}: záloha SELHALA\n{e}"),
    };
    if let Err(e) = telegram_send(cfg, &text) {
        eprintln!("{}{e}", tr!("warning: ", "varování: "));
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((cmd, rest)) = args.split_first() else {
        if io::stdin().is_terminal() && io::stdout().is_terminal() {
            let path = config_path()?;
            let cfg = load_config(&path)?;
            return tui::run(path, cfg);
        }
        println!("{}", tr!(USAGE_EN, USAGE_CS));
        return Ok(());
    };
    if matches!(cmd.as_str(), "-h" | "--help" | "help") {
        println!("{}", tr!(USAGE_EN, USAGE_CS));
        return Ok(());
    }
    let path = config_path()?;
    let mut cfg = load_config(&path)?;
    let need_args = || match rest {
        [] => Err(trf!("command {cmd} needs an argument", "příkaz {cmd} vyžaduje argument")),
        _ => Ok(rest),
    };
    let one_arg = || match rest {
        [v] => Ok(v.as_str()),
        _ => Err(trf!("command {cmd} takes exactly one argument", "příkaz {cmd} vyžaduje právě jeden argument")),
    };

    match cmd.as_str() {
        "add" => {
            for arg in need_args()? {
                let src = absolute(arg)?;
                fs::symlink_metadata(&src).map_err(|e| format!("{}: {e}", src.display()))?;
                if cfg.sources.contains(&src) {
                    println!("{}", trf!("already listed: {}", "už je v seznamu: {}", src.display()));
                } else {
                    println!("{}", trf!("added: {}", "přidáno: {}", src.display()));
                    cfg.sources.push(src);
                }
            }
        }
        "remove" => {
            for arg in need_args()? {
                let src = absolute(arg)?;
                let before = cfg.sources.len();
                cfg.sources.retain(|s| *s != src);
                if cfg.sources.len() == before {
                    return Err(trf!("not listed: {}", "není v seznamu: {}", src.display()));
                }
                println!("{}", trf!("removed: {}", "odebráno: {}", src.display()));
            }
        }
        "dest" => {
            let dest = absolute(one_arg()?)?;
            cfg.require_mount = mount_of(&dest);
            match &cfg.require_mount {
                Some(mp) => println!(
                    "{}",
                    trf!(
                        "destination: {} (backups run only while {} is mounted)",
                        "cíl: {} (záloha poběží jen s připojeným {})",
                        dest.display(),
                        mp.display()
                    )
                ),
                None => println!("{}", trf!("destination: {}", "cíl: {}", dest.display())),
            }
            cfg.dest = Some(dest);
        }
        "exclude" => {
            for name in need_args()? {
                if name.contains(['/', '\n']) {
                    return Err(trf!("exclude takes a file name, not a path: {name:?}", "exclude je jméno souboru, ne cesta: {name:?}"));
                }
                if !cfg.excludes.contains(name) {
                    cfg.excludes.push(name.clone());
                }
            }
        }
        "unexclude" => {
            for name in need_args()? {
                cfg.excludes.retain(|e| e != name);
            }
        }
        "keep" => cfg.keep = parse_keep(one_arg()?)?,
        "name" => {
            let name = one_arg()?;
            check_name(name)?;
            cfg.name = name.to_string();
        }
        "schedule" => {
            println!("{}", set_schedule(need_args()?.join(" ").trim())?);
            return Ok(());
        }
        "show" | "list" => {
            show(&path, &cfg);
            return Ok(());
        }
        "run" => {
            let dry_run = match rest {
                [] => false,
                [flag] if flag == "--dry-run" => true,
                _ => return Err(tr!("run only accepts --dry-run", "run přijímá jen volbu --dry-run").into()),
            };
            let result = backup(&cfg, dry_run);
            if !dry_run {
                notify(&cfg, &result);
            }
            return result.map(|_| ());
        }
        "telegram" => match rest {
            [off] if off == "off" => {
                cfg.telegram_chat = None;
                cfg.telegram_token_file = None;
                println!("{}", tr!("Telegram messages turned off", "zprávy na Telegram vypnuty"));
            }
            [test] if test == "test" => {
                let text = trf!(
                    "🔔 lafe-backup on {}: test message, Telegram works",
                    "🔔 lafe-backup na {}: zkušební zpráva, Telegram funguje",
                    hostname()
                );
                telegram_send(&cfg, &text)?;
                println!("{}", tr!("test message sent", "zkušební zpráva odeslána"));
                return Ok(());
            }
            [chat, file] => {
                let file = absolute(file)?;
                fs::metadata(&file).map_err(|e| trf!("cannot read {}: {e}", "nelze číst {}: {e}", file.display()))?;
                cfg.telegram_chat = Some(chat.clone());
                cfg.telegram_token_file = Some(file);
                println!("{}", trf!("Telegram: chat {chat} (try it: lafe-backup telegram test)", "Telegram: chat {chat} (vyzkoušej: lafe-backup telegram test)"));
            }
            _ => {
                return Err(tr!(
                    "usage: lafe-backup telegram <chat_id> <token_file> | test | off",
                    "použití: lafe-backup telegram <chat_id> <soubor_s_tokenem> | test | off"
                )
                .into())
            }
        },
        "notify" => cfg.notify_failures_only = parse_notify(one_arg()?)?,
        other => return Err(trf!("unknown command: {other} (see lafe-backup --help)", "neznámý příkaz: {other} (viz lafe-backup --help)")),
    }
    save_config(&path, &cfg)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}{e}", tr!("error: ", "chyba: "));
            ExitCode::FAILURE
        }
    }
}
