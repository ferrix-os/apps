//! The table of networks -- whose each is, and in which country
//! (`ferrix_lode_core::nets`) -- read beside the window's work, and fetched
//! again when its Update is pressed.
//!
//! It is iptoasn.com's, public domain and made anew every hour. The whole table
//! is fetched and looked up here, so nobody is told which addresses a log has.
//! It lies beside `lode-receive`'s stores, which puts a client's country on a
//! record as it comes: that is kept, since networks change hands.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use ferrix_lode_core::gzip;
use ferrix_lode_core::nets::Nets;

/// Where the table is from.
pub const SOURCE: &str = "https://iptoasn.com/data/ip2asn-combined.tsv.gz";
/// Its file, as `lode-receive` has it (`lode_net::watch::NETS`).
pub const FILE: &str = ".networks.tsv.gz";
/// The largest one unpacked.
const MOST: usize = 256 * 1024 * 1024;
/// The fewest ranges one has: less is an error's page, or half a table.
const FEWEST: usize = 100_000;

/// The table read last, for whoever labels a record.
static TABLE: RwLock<Option<Arc<Nets>>> = RwLock::new(None);

/// The table read last.
#[must_use]
pub fn table() -> Option<Arc<Nets>> {
    TABLE.read().ok().and_then(|table| table.clone())
}

/// What the thread that reads or fetches says when it is done.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Done {
    /// The table is there, of this day; whether it was fetched just now.
    Read(u64, bool),
    /// There is none yet.
    None,
    /// It could not be fetched or read.
    Failed(String),
}

/// The table's state in the window.
#[derive(Debug, Default)]
pub struct Networks {
    /// Its file, once known.
    path: Option<PathBuf>,
    /// The day of the table in use, in microseconds since 1970.
    pub day_us: Option<u64>,
    /// Whether a thread is at it.
    pub busy: bool,
    /// What it said.
    done: Arc<Mutex<Option<Done>>>,
}

/// What came of a look at the thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct News {
    /// Whether there is another table: what records say is to be said again.
    pub table: bool,
    /// What to tell the person, if they asked for it.
    pub say: Option<String>,
}

impl Networks {
    /// Read the table under `root`, on a thread of its own.
    pub fn open(&mut self, root: &Path) {
        let path = root.join(FILE);
        self.path = Some(path.clone());
        self.begin(move || match read(&path) {
            Ok(Some(day)) => Done::Read(day, false),
            Ok(None) => Done::None,
            Err(why) => Done::Failed(why),
        });
    }

    /// Read it now, for a picture drawn once.
    pub fn open_now(&mut self, root: &Path) {
        let path = root.join(FILE);
        self.day_us = read(&path).ok().flatten();
        self.path = Some(path);
    }

    /// Fetch the table of today.
    pub fn update(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.begin(move || match fetch(&path) {
            Ok(day) => Done::Read(day, true),
            Err(why) => Done::Failed(why),
        });
    }

    /// Do `work` on a thread, unless one is at it.
    fn begin(&mut self, work: impl FnOnce() -> Done + Send + 'static) {
        if self.busy {
            return;
        }
        let done = Arc::clone(&self.done);
        self.busy = std::thread::Builder::new()
            .name("networks".to_owned())
            .spawn(move || {
                let what = work();
                if let Ok(mut done) = done.lock() {
                    *done = Some(what);
                }
            })
            .is_ok();
    }

    /// What the thread said, once.
    pub fn poll(&mut self) -> Option<News> {
        let done = self.done.lock().ok()?.take()?;
        self.busy = false;
        Some(match done {
            Done::Read(day, fetched) => {
                self.day_us = Some(day);
                News {
                    table: true,
                    say: fetched.then(|| {
                        format!(
                            "Countries and networks are of {} now",
                            crate::app::day(day, 0)
                        )
                    }),
                }
            }
            Done::None => News {
                table: false,
                say: None,
            },
            Done::Failed(why) => News {
                table: false,
                say: Some(format!("The list of networks: {why}")),
            },
        })
    }

    /// The line at the sidebar's foot, and what a press on it does.
    #[must_use]
    pub fn line(&self) -> (String, &'static str) {
        if self.busy {
            return ("Countries · …".to_owned(), "");
        }
        match self.day_us {
            Some(day) => {
                let said = crate::app::day(day, 0);
                let line = if is_old(day) {
                    let civil = ferrix_lode_core::time::Civil::at(day, 0);
                    format!("Countries {said} {}", civil.year)
                } else {
                    format!("Countries · {said}")
                };
                (line, "Update")
            }
            None => ("No countries yet".to_owned(), "Fetch"),
        }
    }
}

/// The table in `path` put in use: its day, or none when there is no file.
fn read(path: &Path) -> Result<Option<u64>, String> {
    let Ok(packed) = std::fs::read(path) else {
        return Ok(None);
    };
    let nets = unpacked(&packed)?;
    let day = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| u64::try_from(since.as_micros()).ok())
        .unwrap_or(0);
    if let Ok(mut table) = TABLE.write() {
        *table = Some(Arc::new(nets));
    }
    Ok(Some(day))
}

/// The table `packed` is.
fn unpacked(packed: &[u8]) -> Result<Nets, String> {
    let nets = gzip::unpack(packed, MOST)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| Nets::read(&text))
        .ok_or("what came is no such list")?;
    if nets.len() < FEWEST {
        return Err(format!("only {} networks came", nets.len()));
    }
    Ok(nets)
}

/// Fetch the table to `path` and put it in use. What was there stays until
/// what came was read whole.
fn fetch(path: &Path) -> Result<u64, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let beside = path.with_extension("new");
    let done = Command::new("curl")
        // `-q` first: no configuration of the user's own. `-R`: the file's time
        // is the table's, which is its day.
        .args(["-q", "-sS", "--fail", "--location", "--proto", "=https"])
        .args([
            "--proto-redir",
            "=https",
            "--max-time",
            "120",
            "--max-filesize",
            "100000000",
        ])
        .args(["-R", "-o"])
        .arg(&beside)
        .arg(SOURCE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|error| format!("curl: {error}"))?;
    let checked = if done.status.success() {
        std::fs::read(&beside)
            .map_err(|error| error.to_string())
            .and_then(|packed| unpacked(&packed))
            .map(|_| ())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim().to_owned())
    };
    let moved =
        checked.and_then(|()| std::fs::rename(&beside, path).map_err(|error| error.to_string()));
    if let Err(why) = moved {
        let _ = std::fs::remove_file(&beside);
        return Err(why);
    }
    read(path)?.ok_or_else(|| "it is gone again".to_owned())
}

/// Whether the table of `day_us` is one to renew: networks change hands slowly.
#[must_use]
pub fn is_old(day_us: u64) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_micros()).ok())
        .unwrap_or(0);
    now.saturating_sub(day_us) > 60 * 86_400_000_000
}

#[cfg(test)]
mod tests {
    use super::{Networks, is_old, unpacked};

    #[test]
    fn what_is_no_table_is_not_taken_for_one() {
        assert!(unpacked(b"<html>not found</html>").is_err());
        // One range in a stored block: gzip, a table, and far too short.
        let line = b"192.0.2.0\t192.0.2.255\t64500\tDE\tEX Example\n";
        let length = u16::try_from(line.len()).unwrap();
        let mut packed = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1];
        packed.extend(length.to_le_bytes());
        packed.extend((!length).to_le_bytes());
        packed.extend(line);
        packed.extend([0; 4]);
        packed.extend(u32::from(length).to_le_bytes());
        assert_eq!(unpacked(&packed).unwrap_err(), "only 1 networks came");
    }

    #[test]
    fn the_line_says_the_day_and_what_a_press_does() {
        let mut networks = Networks::default();
        assert_eq!(networks.line(), ("No countries yet".to_owned(), "Fetch"));
        // Of long ago, with its year.
        networks.day_us = Some(1_598_053_948_000_000);
        assert_eq!(
            networks.line(),
            ("Countries 21 Aug 2020".to_owned(), "Update")
        );
        networks.busy = true;
        assert_eq!(networks.line().1, "");
        assert!(is_old(0));
        // A directory with no table is no error: it was never fetched.
        let dir = std::env::temp_dir().join("lode-no-networks");
        let mut networks = Networks::default();
        networks.open(&dir);
        let news = loop {
            if let Some(news) = networks.poll() {
                break news;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(!news.table && news.say.is_none() && !networks.busy);
    }

    /// From the internet: `cargo test -- --ignored fetched`, `LODE_RECEIVE_DIR`
    /// saying where to.
    #[test]
    #[ignore = "fetches 11 MB from the internet"]
    fn the_table_is_fetched_and_looked_up_in() {
        let root = crate::cli::receive_root().unwrap();
        let mut networks = Networks::default();
        networks.open(&root);
        let wait = |networks: &mut Networks| loop {
            if let Some(news) = networks.poll() {
                break news;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = wait(&mut networks);
        networks.update();
        let news = wait(&mut networks);
        assert!(news.table, "{news:?}");
        println!("{} / {:?}", networks.line().0, news.say);
        let table = super::table().unwrap();
        println!(
            "{} networks; 8.8.8.0/24 is {:?}",
            table.len(),
            table.of("8.8.8.0/24")
        );
        assert_eq!(table.of("8.8.8.8").map(|(country, _)| country), Some("US"));
    }
}
