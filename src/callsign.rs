use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

const URL: &str = "https://www.country-files.com/cty/cty_wt_mod.dat";
const MAX_FILE: u64 = 5_000_000;
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub country: String,
    pub cq: String,
    pub itu: String,
    pub continent: String,
    pub latitude: String,
    pub longitude: String,
    pub utc: String,
}

impl Entity {
    fn valid(&self) -> bool {
        !self.country.chars().any(char::is_control)
            && self.cq.parse::<u16>().is_ok()
            && self.itu.parse::<u16>().is_ok()
            && self.continent.len() == 2
            && self.continent.bytes().all(|c| c.is_ascii_uppercase())
            && self
                .latitude
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && n.abs() <= 90.0)
            && self
                .longitude
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && n.abs() <= 180.0)
            && self
                .utc
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && n.abs() <= 24.0)
    }
}

pub struct Database {
    prefixes: HashMap<String, Entity>,
    exact: HashMap<String, Entity>,
}

pub fn plausible_base_callsign(part: &str) -> bool {
    if part.len() > 20 || !part.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    let Some(digit) = part.bytes().rposition(|c| c.is_ascii_digit()) else {
        return false;
    };
    digit > 0
        && digit + 1 < part.len()
        && part.as_bytes()[digit + 1..].iter().any(u8::is_ascii_alphabetic)
}

impl Database {
    pub fn parse(data: &str) -> Result<Self, String> {
        let content: String = data
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .map(str::trim)
            .collect();
        if !content.trim_end().ends_with(';') {
            return Err("file CTY incompleto".into());
        }
        let mut db = Self {
            prefixes: HashMap::new(),
            exact: HashMap::new(),
        };
        for record in content
            .split(';')
            .filter(|record| !record.trim().is_empty())
        {
            let fields: Vec<&str> = record.split(':').map(str::trim).collect();
            if fields.len() != 9 || fields[..8].iter().any(|field| field.is_empty()) {
                return Err("record CTY non valido".into());
            }
            let entity = Entity {
                country: fields[0].to_owned(),
                cq: fields[1].to_owned(),
                itu: fields[2].to_owned(),
                continent: fields[3].to_owned(),
                latitude: fields[4].to_owned(),
                longitude: fields[5].to_owned(),
                utc: fields[6].to_owned(),
            };
            if !entity.valid() {
                return Err(format!("dati CTY non validi: {}", fields[0]));
            }
            db.prefixes.insert(
                fields[7].trim_start_matches('*').to_ascii_uppercase(),
                entity.clone(),
            );
            for alias in fields[8]
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let end = alias.find(['(', '[', '<', '{', '~']).unwrap_or(alias.len());
                let key = alias[..end].trim_start_matches('*');
                let (exact, key) = if let Some(key) = key.strip_prefix('=') {
                    (true, key.trim_start_matches('*'))
                } else {
                    (false, key)
                };
                if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'/') {
                    return Err(format!("alias CTY non valido: {alias}"));
                }
                let mut value = entity.clone();
                let mut rest = &alias[end..];
                while !rest.is_empty() {
                    let opener = rest.as_bytes()[0] as char;
                    let closer = match opener {
                        '(' => ')',
                        '[' => ']',
                        '<' => '>',
                        '{' => '}',
                        '~' => '~',
                        _ => return Err(format!("eccezione CTY non valida: {alias}")),
                    };
                    let close = rest[1..]
                        .find(closer)
                        .ok_or_else(|| format!("eccezione CTY incompleta: {alias}"))?
                        + 1;
                    let override_value = &rest[1..close];
                    match opener {
                        '(' => value.cq = override_value.into(),
                        '[' => value.itu = override_value.into(),
                        '{' => value.continent = override_value.into(),
                        '~' => value.utc = override_value.into(),
                        '<' => {
                            let (lat, lon) = override_value
                                .split_once('/')
                                .ok_or_else(|| format!("coordinate CTY non valide: {alias}"))?;
                            value.latitude = lat.into();
                            value.longitude = lon.into();
                        }
                        _ => unreachable!(),
                    }
                    rest = &rest[close + 1..];
                }
                if !value.valid() {
                    return Err(format!("dati CTY non validi per {key}"));
                }
                if exact {
                    db.exact.insert(key.to_ascii_uppercase(), value);
                } else {
                    db.prefixes.insert(key.to_ascii_uppercase(), value);
                }
            }
        }
        if db.prefixes.is_empty() {
            return Err("database CTY vuoto".into());
        }
        Ok(db)
    }

    fn prefix(&self, value: &str) -> Option<&Entity> {
        (1..=value.len())
            .rev()
            .find_map(|end| self.prefixes.get(&value[..end]))
    }

    pub fn lookup(&self, token: &str) -> Option<&Entity> {
        if token.len() > 20 || !token.is_ascii() {
            return None;
        }
        let token = token.to_ascii_uppercase();
        let parts: Vec<&str> = token.split('/').collect();
        if parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric()))
            || parts.iter().any(|part| matches!(*part, "MM" | "AM"))
        {
            return None;
        }
        let bases: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| plausible_base_callsign(part))
            .map(|(index, _)| index)
            .collect();
        if bases.is_empty() {
            return None;
        }
        if let Some(entity) = self.exact.get(&token) {
            return Some(entity);
        }
        let base = *bases.iter().max_by_key(|&&index| parts[index].len())?;
        // A location prefix before or after the home callsign takes precedence.
        for (index, part) in parts.iter().enumerate() {
            if index != base && !(index > base && matches!(*part, "P" | "M" | "QRP" | "A")) {
                if let Some(entity) = self.prefixes.get(*part) {
                    return Some(entity);
                }
            }
        }
        self.prefix(parts[base])
    }
}

fn cache_path() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .ok_or_else(|| io::Error::other("HOME e XDG_CACHE_HOME non impostati"))?;
    Ok(base.join("cwcli").join("cty_wt_mod.dat"))
}

fn read_database(path: &Path) -> Result<Database, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut data = String::new();
    file.take(MAX_FILE + 1)
        .read_to_string(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_FILE {
        return Err("file CTY troppo grande".into());
    }
    Database::parse(&data)
}

fn stop_child(child: &mut Child) -> Result<(), String> {
    if child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                return Err(error.to_string());
            }
        }
    }
    child.wait().map_err(|e| e.to_string())?;
    Ok(())
}

fn download(path: &Path, stop: &AtomicBool) -> Result<Database, String> {
    let parent = path.parent().ok_or("percorso cache non valido")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let temp = parent.join(format!(".cty-{}-{nonce}.tmp", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let mut child = Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--max-time",
                "15",
                "--max-filesize",
                "5000000",
                URL,
            ])
            .stdout(Stdio::from(file))
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("impossibile avviare curl: {e}"))?;
        loop {
            if stop.load(Ordering::Relaxed) {
                stop_child(&mut child)?;
                return Err("aggiornamento interrotto".into());
            }
            let size = match fs::metadata(&temp) {
                Ok(metadata) => metadata.len(),
                Err(error) => {
                    stop_child(&mut child)?;
                    return Err(error.to_string());
                }
            };
            if size > MAX_FILE {
                stop_child(&mut child)?;
                return Err("download CTY troppo grande".into());
            }
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                let output = child.wait_with_output().map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(format!(
                        "download CTY fallito: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let db = read_database(&temp)?;
        fs::rename(&temp, path).map_err(|e| format!("salvataggio cache CTY: {e}"))?;
        Ok(db)
    })();
    if temp.exists() {
        if let Err(error) = fs::remove_file(&temp) {
            return Err(format!(
                "impossibile rimuovere file CTY temporaneo: {error}"
            ));
        }
    }
    result
}

pub fn start(
    stop: Arc<AtomicBool>,
    mut update: impl FnMut(Result<Database, String>) + Send + 'static,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let path = match cache_path() {
            Ok(path) => path,
            Err(error) => {
                update(Err(format!("cache CTY: {error}")));
                return;
            }
        };
        let mut valid = false;
        match read_database(&path) {
            Ok(db) => {
                valid = true;
                update(Ok(db));
            }
            Err(error) if path.exists() => update(Err(format!("cache CTY non valida: {error}"))),
            Err(_) => {}
        }
        loop {
            let fresh = valid
                && fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age < MAX_AGE);
            if !fresh && !stop.load(Ordering::Relaxed) {
                match download(&path, &stop) {
                    Ok(db) => {
                        valid = true;
                        update(Ok(db));
                    }
                    Err(error) if !stop.load(Ordering::Relaxed) => update(Err(format!(
                        "{error}; {}",
                        if valid {
                            "uso cache precedente"
                        } else {
                            "nominativi non disponibili"
                        }
                    ))),
                    Err(_) => {}
                }
            }
            let deadline = std::time::Instant::now() + CHECK_INTERVAL;
            while !stop.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(200));
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# sample
Italy: 15: 28: EU: 42.8: -12.8: -1: I:
 I,IZ,=IZ1ABC(14)[27]<40.0/-10.0>{AF}~2~;
Canary Islands: 33: 36: AF: 28.0: 15.0: 0: EA8:
 EA8;
Spain: 14: 37: EU: 40.0: 3.0: -1: EA:
 EA;
France: 14: 27: EU: 46.0: -2.0: -1: F:
 F;
";

    #[test]
    fn longest_prefix_exact_and_override_fields() {
        let db = Database::parse(SAMPLE).unwrap();
        let exact = db.lookup("iz1abc").unwrap();
        assert_eq!(
            (&*exact.country, &*exact.cq, &*exact.itu),
            ("Italy", "14", "27")
        );
        assert_eq!(
            (
                &*exact.continent,
                &*exact.latitude,
                &*exact.longitude,
                &*exact.utc
            ),
            ("AF", "40.0", "-10.0", "2")
        );
        assert_eq!(db.lookup("IZ1ABCD").unwrap().cq, "15");
        assert_eq!(db.lookup("EA8ABC").unwrap().country, "Canary Islands");
        assert_eq!(db.lookup("EA1ABC").unwrap().country, "Spain");
    }

    #[test]
    fn portable_locations_and_plausibility() {
        let db = Database::parse(SAMPLE).unwrap();
        assert_eq!(db.lookup("IZ1XYZ/P").unwrap().country, "Italy");
        assert_eq!(db.lookup("EA8/IZ1XYZ").unwrap().country, "Canary Islands");
        assert_eq!(db.lookup("IZ1XYZ/EA8").unwrap().country, "Canary Islands");
        assert_eq!(db.lookup("F/IZ1XYZ").unwrap().country, "France");
        assert_eq!(db.lookup("IZ1XYZ/F").unwrap().country, "France");
        for token in [
            "CQ",
            "599",
            "IZ1",
            "EA8/IZ1XYZ/MM",
            "/IZ1XYZ",
            "ZZ1ABC",
            "IZ1XYZ/",
        ] {
            assert!(db.lookup(token).is_none(), "{token}");
        }
    }

    #[test]
    fn rejects_incomplete_and_malformed_data() {
        assert!(Database::parse("").is_err());
        assert!(Database::parse("Italy:15:28:EU:42:-12:-1:I:I").is_err());
        assert!(Database::parse("Italy:15:28:EU:42:-12:-1:I:I(14;").is_err());
        assert!(Database::parse("<html>error</html>").is_err());
    }
}
