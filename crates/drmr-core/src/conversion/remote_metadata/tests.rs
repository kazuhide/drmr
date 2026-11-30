use super::*;
use crate::{
    events::NoSink,
    toolrun::{Secrets, ToolRunner},
};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

type Range = Option<(usize, usize)>;
type Requests = Arc<Mutex<Vec<(String, Range)>>>;

struct Fixture {
    address: SocketAddr,
    requests: Requests,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
    fn new(body: Vec<u8>, redirect_range: Range) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Requests::default();
        let log = requests.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let thread = std::thread::spawn(move || {
            for connection in listener.incoming() {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                serve(connection.unwrap(), &body, redirect_range, &log);
            }
        });
        Self {
            address,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/entry", self.address)
    }

    fn assert_stopped_at_entry(&self, redirect_range: Range) {
        let requests = self.requests.lock().unwrap();
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|(target, _)| target == "/entry"));
        assert_eq!(requests.last().unwrap().1, redirect_range);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn serve(mut socket: TcpStream, body: &[u8], redirect_range: Range, requests: &Requests) {
    let timeout = Some(Duration::from_secs(5));
    socket.set_read_timeout(timeout).unwrap();
    socket.set_write_timeout(timeout).unwrap();
    let mut input = Vec::new();
    while !input.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        input.push(byte[0]);
        assert!(input.len() < 8192);
    }
    let input = std::str::from_utf8(&input).unwrap();
    let target = input.split_ascii_whitespace().nth(1).unwrap();
    let range: Range = input.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.eq_ignore_ascii_case("range") {
            return None;
        }
        let (first, last) = value
            .trim()
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        Some((first.parse().unwrap(), last.parse().unwrap()))
    });
    requests.lock().unwrap().push((target.to_owned(), range));
    if target == "/entry" && range == redirect_range {
        socket
            .write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /alternate\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    } else if let Some((first, last)) = range {
        let last = last.min(body.len() - 1);
        let bytes = &body[first..=last];
        write!(
            socket,
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {first}-{last}/{}\r\nConnection: close\r\n\r\n",
            bytes.len(),
            body.len()
        )
        .unwrap();
        socket.write_all(bytes).unwrap();
    } else {
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        socket.write_all(body).unwrap();
    }
}

fn inspect<T>(
    url: &str,
    operation: impl FnOnce(&mut Remote<'_>) -> Result<T, ConversionError>,
) -> Result<T, ConversionError> {
    let runner = ToolRunner::new(Arc::new(Secrets::default()), Arc::new(NoSink));
    let converter = Converter::new(Arc::new(runner), "unused", "unused");
    let policy = FetchPolicy {
        allow_http: true,
        allow_private_network: true,
        attempts: 1,
        ..FetchPolicy::default()
    };
    converter.with_remote_metadata(url, &policy, operation)
}

#[test]
fn initializer_redirects_stop_before_any_follow_up_request() {
    let bytes = [
        b"\0\0\0\x08ftyp".as_slice(),
        b"\0\0\0\x01moov",
        &24_u64.to_be_bytes(),
        b"\0\0\0\x08free",
    ]
    .concat();
    for redirect_range in [(0, 7), (8, 15), (16, 23), (8, 31)] {
        let fixture = Fixture::new(bytes.clone(), Some(redirect_range));
        let url = fixture.url();
        let result = inspect(&url, |remote| remote.diagnostic_movie(&url, None, 32));
        assert_eq!(result, Err(ConversionError("metadata-redirect-disallowed")));
        fixture.assert_stopped_at_entry(Some(redirect_range));
    }
}

#[test]
fn child_manifest_redirects_stop_during_probes_and_body_reads() {
    let preamble = b"               ";
    let manifest = b"#EXTM3U\n#EXT-X-ENDLIST\n";
    for redirect_range in [
        Some((0, 7)),
        Some((0, preamble.len() + manifest.len() - 1)),
        None,
    ] {
        let bytes = [preamble.as_slice(), manifest].concat();
        let fixture = Fixture::new(bytes, redirect_range);
        let url = fixture.url();
        let result = inspect(&url, |remote| remote.diagnostic_manifest(&url, false));
        assert_eq!(result, Err(ConversionError("metadata-redirect-disallowed")));
        fixture.assert_stopped_at_entry(redirect_range);
    }
}

#[test]
fn operator_manifest_keeps_allowed_origin_redirects() {
    let bytes = b"#EXTM3U\n#EXT-X-ENDLIST\n";
    let fixture = Fixture::new(bytes.to_vec(), Some((0, 7)));
    let url = fixture.url();
    let (observed, effective) =
        inspect(&url, |remote| remote.diagnostic_manifest(&url, true)).unwrap();
    assert_eq!(observed, bytes);
    assert!(effective.ends_with("/alternate"));
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|(target, _)| target == "/alternate")
    );
}
