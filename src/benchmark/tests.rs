use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
};

use super::*;

fn fixture(
    requests: usize,
    transmit: fn(&mut TcpStream, u64, u64),
) -> (String, mpsc::Receiver<(u64, u64)>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/test", server.local_addr().unwrap());
    let (sent, received) = mpsc::channel();
    thread::spawn(move || {
        for stream in server.incoming().take(requests) {
            let stream = stream.unwrap();
            let sent = sent.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((first, last)) = line
                        .to_ascii_lowercase()
                        .trim()
                        .strip_prefix("range: bytes=")
                        .and_then(|value| value.split_once('-'))
                    {
                        range = Some((first.parse().unwrap(), last.parse().unwrap()));
                    }
                }
                let (first, last) = range.expect("Range header");
                sent.send((first, last)).unwrap();
                transmit(reader.get_mut(), first, last);
            });
        }
    });
    (url, received)
}

#[test]
fn large_caps_choose_same_nodes_with_enough_bytes() {
    for &source in SOURCES {
        for (cap_mb, bytes) in [
            (100, 100_000_000),
            (512, 536_870_912),
            (1000, 1_000_000_000),
        ] {
            let mut options = Options {
                cap_mb,
                seconds: 60,
                ..Options::default()
            };
            options.normalize();
            assert_eq!(options.seconds, 60);
            let target = options.target(source);
            assert_eq!(target.bytes, bytes);
            let expected = if cap_mb > 100 {
                source.large_file_url.unwrap_or(source.url)
            } else {
                source.url
            };
            assert_eq!(target.url, expected);
        }
    }
}

fn response(stream: &mut TcpStream, first: u64, last: u64) {
    write!(
        stream,
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {first}-{last}/10000\r\nConnection: close\r\n\r\n",
        last - first + 1,
    ).unwrap();
    stream.flush().unwrap();
}

#[tokio::test]
async fn ranges_cover_budget_and_latency_excludes_body_wait() {
    let (source, requests) = fixture(4, |stream, first, last| {
        thread::sleep(Duration::from_millis(40 + first / 20));
        response(stream, first, last);
        thread::sleep(Duration::from_millis(220));
        stream
            .write_all(&vec![0; (last - first + 1) as usize])
            .unwrap();
    });
    let (_owner, mut stop) = watch::channel(false);
    let result = measure(
        &client().unwrap(),
        &source,
        4,
        4099,
        Duration::from_secs(3),
        &mut stop,
        |_, _| {},
    )
    .await;

    let mut ranges: Vec<_> = requests.try_iter().collect();
    ranges.sort_unstable();
    assert_eq!(
        ranges,
        [(0, 1024), (1025, 2049), (2050, 3074), (3075, 4098)]
    );
    assert_eq!(result.status, Status::Complete);
    assert_eq!(result.successful, 4);
    assert_eq!(result.bytes, 4099);
    assert!((result.seconds - result.latency_ms.unwrap() / 1000.0) > 0.17);
}

#[tokio::test]
async fn timeout_preserves_sampled_bytes_and_invalid_range_is_rejected() {
    let (slow, _requests) = fixture(1, |stream, first, last| {
        response(stream, first, last);
        stream.write_all(b"x").unwrap();
        thread::sleep(Duration::from_secs(1));
    });
    let (invalid, _requests) = fixture(1, |stream, _, _| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx")
            .unwrap();
    });
    let (_owner, mut stop) = watch::channel(false);
    let client = client().unwrap();
    let timeout = measure(
        &client,
        &slow,
        1,
        4096,
        Duration::from_millis(400),
        &mut stop,
        |_, _| {},
    )
    .await;
    assert_eq!(timeout.status, Status::Complete);
    assert_eq!(timeout.bytes, 1);
    assert!(timeout.latency_ms.is_some());
    assert!(timeout.seconds <= 0.4);

    let rejected = measure(
        &client,
        &invalid,
        1,
        4096,
        Duration::from_secs(2),
        &mut stop,
        |_, _| {},
    )
    .await;
    assert_eq!(rejected.status, Status::Failed);
    assert_eq!(rejected.bytes, 0);
    assert!(rejected.latency_ms.is_none());

    let (_owner, mut stop) = watch::channel(true);
    let stopped = measure(
        &client,
        &slow,
        1,
        4096,
        Duration::from_secs(2),
        &mut stop,
        |_, _| {},
    )
    .await;
    assert_eq!(stopped.status, Status::Stopped);
    assert_eq!(stopped.bytes, 0);
}
