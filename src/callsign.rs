use crate::shutdown::Shutdown;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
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
        && part.as_bytes()[digit + 1..]
            .iter()
            .any(u8::is_ascii_alphabetic)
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

pub fn cache_path() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .ok_or_else(|| io::Error::other("HOME e XDG_CACHE_HOME non impostati"))?;
    let base = if base.is_absolute() {
        base
    } else {
        std::env::current_dir()?.join(base)
    };
    Ok(base.join("cwcli").join("cty_wt_mod.dat"))
}

pub fn cache_information(path: &Path) -> [String; 2] {
    let updated = match fs::metadata(path).and_then(|metadata| metadata.modified()) {
        Ok(time) => match format_local_time(time) {
            Ok(date) => date,
            Err(error) => format!("unavailable ({error})"),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => "not downloaded".into(),
        Err(error) => format!("unavailable ({error})"),
    };
    [
        format!("CTY updated: {updated}"),
        format!("CTY file: {}", path.display()),
    ]
}

fn format_local_time(time: SystemTime) -> io::Result<String> {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|error| io::Error::other(format!("invalid modification time: {error}")))?
        .as_secs()
        .try_into()
        .map_err(|_| io::Error::other("modification time out of range"))?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // localtime_r initializes the output structure on success.
    let result = unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()) };
    if result.is_null() {
        return Err(io::Error::last_os_error());
    }
    let local = unsafe { local.assume_init() };
    Ok(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
    ))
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

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let response = ureq::AgentBuilder::new()
        .redirects(0)
        .build()
        .get(url)
        .timeout(Duration::from_secs(15))
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(status, _) => format!("download CTY fallito: HTTP {status}"),
            error => format!("download CTY fallito: {error}"),
        })?;
    if !(200..300).contains(&response.status()) {
        return Err(format!("download CTY fallito: HTTP {}", response.status()));
    }
    let mut data = Vec::new();
    response
        .into_reader()
        .take(MAX_FILE + 1)
        .read_to_end(&mut data)
        .map_err(|error| format!("download CTY fallito: {error}"))?;
    if data.len() as u64 > MAX_FILE {
        return Err("download CTY troppo grande".into());
    }
    Ok(data)
}

fn download(path: &Path, stop: &Shutdown) -> Result<Database, String> {
    download_from(URL, path, stop)
}

fn download_from(url: &str, path: &Path, stop: &Shutdown) -> Result<Database, String> {
    if stop.is_requested() {
        return Err("aggiornamento interrotto".into());
    }
    let url = url.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = sender.send(fetch(&url));
    });
    let data = loop {
        if stop.is_requested() {
            return Err("aggiornamento interrotto".into());
        }
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => break result?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("thread download CTY terminato".into())
            }
        }
    };
    let parent = path.parent().ok_or("percorso cache non valido")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let temp = parent.join(format!(".cty-{}-{nonce}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        file.write_all(&data)
            .map_err(|e| format!("scrittura cache CTY: {e}"))?;
        let db = read_database(&temp)?;
        if stop.is_requested() {
            return Err("aggiornamento interrotto".into());
        }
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
    stop: Shutdown,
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
            if !fresh && !stop.is_requested() {
                match download(&path, &stop) {
                    Ok(db) => {
                        valid = true;
                        update(Ok(db));
                    }
                    Err(error) if !stop.is_requested() => update(Err(format!(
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
            while !stop.is_requested() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(200));
            }
            if stop.is_requested() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Instant;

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

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("cwvista-cty-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn serve_once(status: &str, body: Vec<u8>) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cty", listener.local_addr().unwrap());
        let status = status.to_owned();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = [0; 1024];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            let _ = stream.write_all(&body);
        });
        (url, server)
    }

    #[test]
    fn cache_information_shows_path_and_modification_time() {
        let dir = TestDir::new();
        let path = dir.0.join("cty.dat");
        let missing = cache_information(&path);
        assert_eq!(missing[0], "CTY updated: not downloaded");
        assert_eq!(missing[1], format!("CTY file: {}", path.display()));
        fs::write(&path, SAMPLE).unwrap();
        let present = cache_information(&path);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            present[0],
            format!("CTY updated: {}", format_local_time(modified).unwrap())
        );
        assert_eq!(present[1], missing[1]);
    }

    #[test]
    fn download_validates_before_replacing_cache() {
        let dir = TestDir::new();
        let path = dir.0.join("cty.dat");
        fs::write(&path, SAMPLE).unwrap();
        let stop = Shutdown::default();
        for (status, body, expected) in [
            ("200 OK", b"<html>invalid</html>".to_vec(), "CTY"),
            ("500 Internal Server Error", Vec::new(), "HTTP"),
            ("200 OK", vec![b'x'; MAX_FILE as usize + 1], "troppo grande"),
        ] {
            let (url, server) = serve_once(status, body);
            let error = match download_from(&url, &path, &stop) {
                Ok(_) => panic!("invalid download accepted"),
                Err(error) => error,
            };
            server.join().unwrap();
            assert!(error.contains(expected), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
        let (url, server) = serve_once("200 OK", SAMPLE.replace("Italy:", "Italia:").into_bytes());
        let db = download_from(&url, &path, &stop).unwrap();
        server.join().unwrap();
        assert_eq!(db.lookup("IZ1XYZ").unwrap().country, "Italia");
        assert!(fs::read_to_string(&path).unwrap().contains("Italia:"));
    }

    #[test]
    fn stalled_download_can_be_stopped_without_changing_cache() {
        let dir = TestDir::new();
        let path = dir.0.join("cty.dat");
        fs::write(&path, SAMPLE).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cty", listener.local_addr().unwrap());
        let (accepted, ready) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let server = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            accepted.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        let stop = Shutdown::default();
        let worker_stop = stop.clone();
        let worker_path = path.clone();
        let (finished, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            finished
                .send(download_from(&url, &worker_path, &worker_stop))
                .unwrap();
        });
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        stop.request();
        let start = Instant::now();
        let outcome = result.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(outcome, Err(ref error) if error == "aggiornamento interrotto"));
        assert!(start.elapsed() < Duration::from_secs(2));
        release.send(()).unwrap();
        worker.join().unwrap();
        server.join().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn truncated_download_does_not_replace_cache() {
        let dir = TestDir::new();
        let path = dir.0.join("cty.dat");
        fs::write(&path, SAMPLE).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cty", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            assert!(stream.read(&mut request).unwrap() > 0);
            let body = SAMPLE.replace("Italy:", "Italia:");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + 100
            )
            .unwrap();
        });
        let result = download_from(&url, &path, &Shutdown::default());
        server.join().unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "requires Internet access to the public CTY database"]
    fn downloads_public_database_over_https() {
        let data = fetch(URL).unwrap();
        let db = Database::parse(std::str::from_utf8(&data).unwrap()).unwrap();
        assert!(db.lookup("IZ1XYZ").is_some());
    }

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
