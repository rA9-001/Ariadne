//! Looks for a newer version on GitHub, and puts it in the place of this one.
//!
//! Only when somebody asks for it. Windows downloads and checks the file with parts of its own,
//! which are not even loaded before that. A program that is running cannot be overwritten, but it
//! can get another name, so nothing else has to run for this.

use crate::loc::{Key, t, tf};
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::ERROR_SHARING_VIOLATION, Networking::WinHttp::*, Security::Cryptography::*,
    },
    core::{HSTRING, PCWSTR, w},
};

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const FILE: &str = "ariadne.exe";
/// More than this is not Ariadne.
const LARGEST: usize = 64 << 20;

pub type Version = [u32; 3];

/// A version that can be downloaded.
#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: Version,
    size: usize,
    /// SHA-256 of the file.
    digest: [u8; 32],
}

/// What there is to tell the window.
pub enum News {
    /// There is nothing newer.
    Latest,
    Newer(Release),
    /// The new version is where this one was.
    Installed,
    Failed(String),
}

enum Trouble {
    NoAnswer,
    /// GitHub has something else to say, such as 403 for too many questions.
    Status(u32),
    Damaged,
    File(io::Error),
}

impl Trouble {
    fn explain(&self) -> String {
        match self {
            Self::NoAnswer => t(Key::NoAnswer).into(),
            Self::Status(status) => tf(Key::OddAnswer, &[&status.to_string()]),
            Self::Damaged => t(Key::BadDownload).into(),
            Self::File(error) => crate::explain(error),
        }
    }
}

pub fn text(version: Version) -> String {
    version.map(|number| number.to_string()).join(".")
}

fn version(text: &str) -> Option<Version> {
    let numbers = text.split('.').map(|number| number.parse().ok());
    numbers.collect::<Option<Vec<u32>>>()?.try_into().ok()
}

fn own_version() -> Version {
    version(env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// Where new versions come from. The tests have a place of their own.
pub struct Source {
    /// Says what the latest version is.
    latest: String,
    /// The folder with a folder for each version.
    files: String,
}

impl Default for Source {
    fn default() -> Self {
        // To try what happens without publishing anything. Nobody else may decide what is installed.
        #[cfg(debug_assertions)]
        if let Ok(server) = std::env::var("ARIADNE_UPDATES") {
            return Self::on(&server);
        }
        let api = REPOSITORY.replace("https://github.com/", "https://api.github.com/repos/");
        Self {
            latest: format!("{api}/releases/latest"),
            files: format!("{REPOSITORY}/releases/download"),
        }
    }
}

impl Source {
    #[cfg(any(test, debug_assertions))]
    fn on(server: &str) -> Self {
        Self {
            latest: format!("{server}/latest"),
            files: format!("{server}/files"),
        }
    }

    pub fn look(&self) -> News {
        match self.latest() {
            Ok(release) if release.version > own_version() => News::Newer(release),
            Ok(_) => News::Latest,
            Err(trouble) => News::Failed(trouble.explain()),
        }
    }

    fn latest(&self) -> Result<Release, Trouble> {
        let answer = fetch(&self.latest, 1 << 20)?;
        Json::read(&answer)
            .and_then(|answer| release(&answer))
            .ok_or(Trouble::Damaged)
    }

    /// Puts this version in the place of the running program.
    pub fn install(&self, release: &Release) -> News {
        let exe = std::env::current_exe().map_err(Trouble::File);
        match exe.and_then(|exe| self.install_as(release, &exe)) {
            Ok(()) => News::Installed,
            Err(trouble) => News::Failed(trouble.explain()),
        }
    }

    fn install_as(&self, release: &Release, exe: &Path) -> Result<(), Trouble> {
        // Another window may have done all of this before.
        if fs::read(exe).is_ok_and(|program| release.is(&program)) {
            return Ok(());
        }
        let url = format!("{}/v{}/{FILE}", self.files, text(release.version));
        let program = fetch(&url, release.size)?;
        if !release.is(&program) {
            return Err(Trouble::Damaged);
        }
        replace(exe, &program).map_err(Trouble::File)
    }
}

impl Release {
    fn is(&self, program: &[u8]) -> bool {
        program.len() == self.size && digest(program) == Some(self.digest)
    }
}

fn digest(bytes: &[u8]) -> Option<[u8; 32]> {
    let mut digest = [0; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut digest) };
    status.is_ok().then_some(digest)
}

// ---------- Putting it in place ----------

/// What a replaced program is called until nothing runs it any more. A window that is still open
/// may keep one of them for days.
const BEFORE: [&str; 3] = ["before-update", "before-update-2", "before-update-3"];

fn beside(exe: &Path, ending: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".");
    name.push(ending);
    name.into()
}

/// Whether there is no such file any more.
fn is_gone(path: &Path) -> bool {
    fs::remove_file(path).map_or_else(|error| error.kind() == ErrorKind::NotFound, |()| true)
}

/// Whatever goes wrong, there is a program under this name afterwards.
fn replace(exe: &Path, program: &[u8]) -> io::Result<()> {
    let new = beside(exe, "new");
    let done = write(&new, program).and_then(|()| {
        let mut before = BEFORE.iter().map(|ending| beside(exe, ending));
        let before = before
            .find(|before| is_gone(before))
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION.0 as i32))?;
        fs::rename(exe, &before)?;
        rename(&new, exe).inspect_err(|_| drop(rename(&before, exe)))
    });
    if done.is_err() {
        let _ = fs::remove_file(new);
    }
    done
}

/// Nobody else can write to the file in the meantime, and it is on the disk afterwards.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = options.share_mode(0).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Programs that look for viruses open every new file for a moment.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    for _ in 0..40 {
        if fs::rename(from, to).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    fs::rename(from, to)
}

/// Deletes what was replaced. Its last window may take a moment to end.
pub fn tidy_up() {
    if let Ok(exe) = std::env::current_exe() {
        tidy(&exe);
    }
}

fn tidy(exe: &Path) {
    for before in BEFORE.map(|ending| beside(exe, ending)) {
        for _ in 0..30 {
            if is_gone(&before) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

// ---------- Downloading ----------

/// A session, a connection or a request.
struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self, Trouble> {
        if handle.is_null() {
            Err(Trouble::NoAnswer)
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Reads what is at this address, up to this many bytes. Windows checks the certificate, and does
/// not follow from a safe address to one that is not.
fn fetch(url: &str, most: usize) -> Result<Vec<u8>, Trouble> {
    let (scheme, rest) = url.split_once("://").ok_or(Trouble::NoAnswer)?;
    let (host, path) = rest.split_once('/').ok_or(Trouble::NoAnswer)?;
    let (flags, port) = match scheme {
        "https" => (WINHTTP_FLAG_SECURE, INTERNET_DEFAULT_HTTPS_PORT),
        _ => (WINHTTP_OPEN_REQUEST_FLAGS(0), INTERNET_DEFAULT_HTTP_PORT),
    };
    let (host, port) = match host.split_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| Trouble::NoAnswer)?),
        None => (host, port),
    };
    let none = PCWSTR::null();
    let no_answer = |_| Trouble::NoAnswer;
    unsafe {
        let proxy = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
        let session = Handle::new(WinHttpOpen(w!("Ariadne"), proxy, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000).map_err(no_answer)?;
        let connection = WinHttpConnect(session.0, &HSTRING::from(host), port, 0);
        let connection = Handle::new(connection)?;
        let path = HSTRING::from(format!("/{path}"));
        let types = std::ptr::null();
        let request = WinHttpOpenRequest(connection.0, w!("GET"), &path, none, none, types, flags);
        let request = Handle::new(request)?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(no_answer)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(no_answer)?;

        let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        let to = Some((&raw mut status).cast());
        let first = std::ptr::null_mut();
        WinHttpQueryHeaders(request.0, what, none, to, &mut size, first).map_err(no_answer)?;
        if status != 200 {
            return Err(Trouble::Status(status));
        }
        let mut all = Vec::new();
        let mut part = vec![0u8; 64 << 10];
        loop {
            let mut read = 0;
            let room = part.len() as u32;
            WinHttpReadData(request.0, part.as_mut_ptr().cast(), room, &mut read)
                .map_err(no_answer)?;
            if read == 0 {
                return Ok(all);
            }
            all.extend_from_slice(&part[..read as usize]);
            if all.len() > most {
                return Err(Trouble::Damaged);
            }
        }
    }
}

// ---------- What GitHub says ----------

fn release(answer: &Json) -> Option<Release> {
    let tag = answer.get("tag_name")?.text()?;
    let Json::List(files) = answer.get("assets")? else {
        return None;
    };
    let name = |file: &&Json| file.get("name").and_then(Json::text) == Some(FILE);
    let file = files.iter().find(name)?;
    let Json::Number(size) = file.get("size")? else {
        return None;
    };
    Some(Release {
        version: version(tag.strip_prefix('v')?)?,
        size: usize::try_from(*size)
            .ok()
            .filter(|&size| size <= LARGEST)?,
        digest: bytes(file.get("digest")?.text()?.strip_prefix("sha256:")?)?,
    })
}

/// 32 bytes, written as 64 digits.
fn bytes(digits: &str) -> Option<[u8; 32]> {
    if digits.len() != 64 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

/// As much of JSON as GitHub needs for an answer.
#[derive(PartialEq, Debug)]
enum Json {
    Text(String),
    /// A whole one that is not negative.
    Number(u64),
    List(Vec<Json>),
    Map(Vec<(String, Json)>),
    /// `true`, `false`, `null` and other numbers. Nothing here depends on them.
    Other,
}

impl Json {
    fn read(text: &[u8]) -> Option<Self> {
        let mut reader = Reader(text);
        let json = reader.value(0)?;
        reader.next().is_none().then_some(json)
    }

    fn get(&self, name: &str) -> Option<&Self> {
        let Self::Map(all) = self else {
            return None;
        };
        all.iter()
            .find(|(key, _)| key == name)
            .map(|(_, json)| json)
    }

    fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    /// The next character that is not a space.
    fn next(&mut self) -> Option<u8> {
        self.0 = self.0.trim_ascii_start();
        self.0.first().copied()
    }

    /// Goes past this character, if it is the next one.
    fn take(&mut self, wanted: u8) -> bool {
        let is_there = self.next() == Some(wanted);
        self.0 = &self.0[is_there as usize..];
        is_there
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > 32 {
            return None;
        }
        Some(match self.next()? {
            b'"' => Json::Text(self.text()?),
            b'[' => Json::List(self.all(b']', |reader| reader.value(depth + 1))?),
            b'{' => Json::Map(self.all(b'}', |reader| {
                let name = reader.text()?;
                reader
                    .take(b':')
                    .then(|| reader.value(depth + 1))?
                    .map(|value| (name, value))
            })?),
            _ => {
                let is_part = |c: &u8| c.is_ascii_alphanumeric() || b"+-.".contains(c);
                let length = self.0.iter().take_while(|c| is_part(c)).count();
                let (word, rest) = self.0.split_at(length);
                self.0 = rest;
                let word = std::str::from_utf8(word)
                    .ok()
                    .filter(|word| !word.is_empty())?;
                word.parse().map_or(Json::Other, Json::Number)
            }
        })
    }

    /// Everything up to the bracket at the end.
    fn all<T>(&mut self, end: u8, mut one: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        self.0 = &self.0[1..];
        let mut all = Vec::new();
        if self.take(end) {
            return Some(all);
        }
        loop {
            all.push(one(self)?);
            if self.take(end) {
                return Some(all);
            }
            if !self.take(b',') {
                return None;
            }
        }
    }

    fn text(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }
        let mut text = Vec::new();
        loop {
            let (&c, rest) = self.0.split_first()?;
            self.0 = rest;
            match c {
                b'"' => return String::from_utf8(text).ok(),
                b'\\' => {
                    let (&c, rest) = self.0.split_first()?;
                    self.0 = rest;
                    text.push(match c {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'u' => {
                            // Only in texts for people, which nobody reads here.
                            self.0 = self.0.get(4..)?;
                            b'?'
                        }
                        c => c,
                    });
                }
                c => text.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, net::TcpListener};

    /// Answers one question after the other on this PC, and returns its address.
    fn serve(answers: Vec<(&'static str, u32, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for (path, status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut question = Vec::new();
                while !question.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    question.push(byte[0]);
                }
                let question = String::from_utf8(question).unwrap();
                assert!(question.starts_with(&format!("GET {path} ")), "{question}");
                let length = body.len();
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).unwrap();
                let _ = stream.write_all(&body);
            }
        });
        address
    }

    fn hex(digest: [u8; 32]) -> String {
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn answer(version: &str, program: &[u8]) -> Vec<u8> {
        let (size, digest) = (program.len(), hex(digest(program).unwrap()));
        format!(
            r#"{{"url": "https://x/\"tag_name\":\"v99.0.0\"", "id": 1.5e3, "draft": false,
            "author": {{"name": "ariadne.exe", "size": 3}}, "tag_name": "v{version}", "body": "a\u00e4\n\"\\",
            "assets": [{{"name": "other.exe", "size": 1, "digest": null}},
            {{"name": "ariadne.exe", "size": {size}, "digest": "sha256:{digest}", "label": ""}}], "x": []}}
            "#
        )
        .into_bytes()
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join("ariadne-update").join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        let all = fs::read_dir(folder).unwrap().flatten();
        let mut names: Vec<_> = all.map(|f| f.file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert_eq!(version("0.10.2"), Some([0, 10, 2]));
        assert!(version("0.10.0") > version("0.9.9"));
        assert!(version("1.0.0") > version("0.10.0"));
        for odd in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1..3",
            "-1.2.3",
            "1.2.3-beta",
        ] {
            assert_eq!(version(odd), None, "{odd}");
        }
        assert_ne!(own_version(), [0; 3]);
        assert_eq!(text(own_version()), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_checksum_is_sha_256() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hex(digest(b"abc").unwrap()), expected);
        assert_eq!(bytes(expected), digest(b"abc"));
        assert_eq!(bytes(&expected[1..]), None);
        assert_eq!(bytes(&expected.replace("ba", "+a")), None);
    }

    #[test]
    fn answers_are_understood_or_refused() {
        let good = answer("1.2.3", b"program");
        let read = |answer: &[u8]| release(&Json::read(answer)?);
        let expected = Release {
            version: [1, 2, 3],
            size: 7,
            digest: digest(b"program").unwrap(),
        };
        assert_eq!(read(&good), Some(expected));
        // An answer that ends too early is none.
        let end = good.trim_ascii_end().len();
        for length in 0..end {
            assert_eq!(read(&good[..length]), None, "{length}");
        }
        let good = String::from_utf8(good).unwrap();
        for (from, to) in [
            ("sha256:", "sha512:"),
            (
                "\"ariadne.exe\", \"size\": 7",
                "\"ariadne.exe\", \"size\": 99999999999",
            ),
            (
                "\"ariadne.exe\", \"size\": 7",
                "\"ariadne.exe\", \"size\": -7",
            ),
            ("\"v1.2.3\"", "\"1.2.3\""),
            ("\"v1.2.3\"", "null"),
            ("\"assets\"", "\"files\""),
        ] {
            assert!(good.contains(from), "{from}");
            assert_eq!(read(good.replace(from, to).as_bytes()), None, "{to}");
        }
        assert_eq!(Json::read(&b"[".repeat(100_000)), None);
        assert_eq!(Json::read(b"<html></html>"), None);
    }

    #[test]
    fn only_something_newer_is_offered() {
        let [major, minor, patch] = own_version();
        let look = |version: Version| {
            let answers = vec![("/latest", 200, answer(&text(version), b"x"))];
            Source::on(&serve(answers)).look()
        };
        assert!(matches!(look([major, minor, patch]), News::Latest));
        assert!(matches!(look([0, 0, 1]), News::Latest));
        let next = [major, minor, patch + 1];
        assert!(matches!(look(next), News::Newer(release) if release.version == next));
    }

    #[test]
    fn trouble_has_an_explanation() {
        let failed = |server: &str| match Source::on(server).look() {
            News::Failed(text) => text,
            _ => panic!(),
        };
        // Nobody is there: the listener is gone at once.
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        assert_eq!(
            failed(&format!("http://{}", nobody.unwrap())),
            t(Key::NoAnswer)
        );
        let limited = serve(vec![("/latest", 403, b"{}".to_vec())]);
        assert!(failed(&limited).contains("403"));
        let odd = serve(vec![("/latest", 200, b"<html>".to_vec())]);
        assert_eq!(failed(&odd), t(Key::BadDownload));
        let endless = serve(vec![("/latest", 200, vec![b' '; 3 << 20])]);
        assert_eq!(failed(&endless), t(Key::BadDownload));
    }

    #[test]
    fn the_real_source_is_github_over_a_safe_connection() {
        let source = Source::default();
        let repository = "https://api.github.com/repos/rA9-001/Ariadne/releases/latest";
        assert_eq!(source.latest, repository);
        assert!(
            source
                .files
                .starts_with("https://github.com/rA9-001/Ariadne/")
        );
    }

    #[test]
    fn only_the_right_file_takes_the_place() {
        let folder = folder("install");
        let exe = folder.join("my explorer.exe");
        fs::write(&exe, "old").unwrap();
        let release = Release {
            version: [9, 0, 0],
            size: 3,
            digest: digest(b"new").unwrap(),
        };
        let install = |status, body: &[u8]| {
            let path = "/files/v9.0.0/ariadne.exe";
            let server = serve(vec![(path, status, body.to_vec())]);
            Source::on(&server).install_as(&release, &exe)
        };
        assert!(matches!(install(200, b"bad"), Err(Trouble::Damaged)));
        assert!(matches!(install(200, b"ne"), Err(Trouble::Damaged)));
        assert!(matches!(
            install(200, b"new and more"),
            Err(Trouble::Damaged)
        ));
        assert!(matches!(install(404, b"new"), Err(Trouble::Status(404))));
        assert_eq!(names(&folder), ["my explorer.exe"]);
        assert_eq!(fs::read(&exe).unwrap(), b"old");

        assert!(install(200, b"new").is_ok());
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        let before = "my explorer.exe.before-update";
        assert_eq!(names(&folder), ["my explorer.exe", before]);
        assert_eq!(fs::read(folder.join(before)).unwrap(), b"old");
        tidy(&exe);
        assert_eq!(names(&folder), ["my explorer.exe"]);
        // It is there already, so nobody is asked for it.
        assert!(
            Source::on("http://nowhere/")
                .install_as(&release, &exe)
                .is_ok()
        );
    }

    #[test]
    fn a_running_program_is_replaced() {
        let folder = folder("running");
        let exe = folder.join("runs.exe");
        // Waits for its input to end, and has no window.
        let sort = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\sort.exe");
        let start = || {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new(&exe)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap()
        };
        let program = fs::read(sort).unwrap();
        fs::write(&exe, &program).unwrap();
        let mut running: Vec<_> = (0..3)
            .map(|_| {
                let process = start();
                replace(&exe, &program).unwrap();
                process
            })
            .collect();
        assert_eq!(names(&folder).len(), 4);
        // There is a window for each of the names, and a program is still there after the refusal.
        assert!(replace(&exe, b"one more").is_err());
        assert_eq!(names(&folder).len(), 4);
        assert_eq!(fs::read(&exe).unwrap(), program);

        let ending = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            for process in &mut running {
                drop(process.stdin.take());
                process.wait().unwrap();
            }
        });
        tidy(&exe);
        ending.join().unwrap();
        assert_eq!(names(&folder), ["runs.exe"]);
    }

    #[test]
    #[ignore = "asks GitHub"]
    fn github_has_a_version_that_can_be_installed() {
        let folder = folder("github");
        let exe = folder.join(FILE);
        fs::write(&exe, "old").unwrap();
        let source = Source::default();
        let release = source
            .latest()
            .map_err(|trouble| trouble.explain())
            .unwrap();
        println!("{release:?}");
        let installed = source.install_as(&release, &exe);
        installed.map_err(|trouble| trouble.explain()).unwrap();
        assert!(fs::read(&exe).unwrap().starts_with(b"MZ"));
    }
}
