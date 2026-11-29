use std::{cell::Cell, sync::mpsc, thread, time::Duration};

use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::{
    Client, StatusCode,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, RANGE},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::watch,
    time::{self, Instant},
};

#[derive(Clone, Copy)]
pub struct Source {
    pub id: &'static str,
    pub name: &'static str,
    pub region: &'static str,
    pub provider: &'static str,
    pub url: &'static str,
    pub file_bytes: u64,
    pub large_file_url: Option<&'static str>,
}

macro_rules! mirror {
    ($id:literal, $name:literal, $region:literal, $host:literal) => {
        Source {
            id: $id,
            name: $name,
            region: $region,
            provider: "Ubuntu 镜像",
            url: concat!(
                "https://",
                $host,
                "/ubuntu-releases/22.04/ubuntu-22.04.5-live-server-amd64.iso"
            ),
            file_bytes: 2_136_926_208,
            large_file_url: None,
        }
    };
}

macro_rules! datapacket {
    ($id:literal, $name:literal, $region:literal) => {
        Source {
            id: $id,
            name: $name,
            region: $region,
            provider: "DataPacket",
            url: concat!("https://", $id, ".download.datapacket.com/100mb.bin"),
            file_bytes: 100_000_000,
            large_file_url: Some(concat!(
                "https://",
                $id,
                ".download.datapacket.com/1000mb.bin"
            )),
        }
    };
}

pub const SOURCES: &[Source] = &[
    mirror!("tuna", "清华 TUNA", "北京", "mirrors.tuna.tsinghua.edu.cn"),
    mirror!("sjtu", "上海交大", "上海", "mirror.sjtu.edu.cn"),
    mirror!("nju", "南京大学", "南京", "mirrors.nju.edu.cn"),
    mirror!("huawei", "华为云", "中国大陆", "mirrors.huaweicloud.com"),
    datapacket!("hkg", "香港", "亚太"),
    datapacket!("tyo", "东京", "亚太"),
    datapacket!("sin", "新加坡", "亚太"),
    datapacket!("syd", "悉尼", "亚太"),
    datapacket!("fra", "法兰克福", "欧洲"),
    datapacket!("lon", "伦敦", "欧洲"),
    datapacket!("lax", "洛杉矶", "北美"),
];

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Single,
    Multi,
    #[default]
    Compare,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::Single, Self::Multi, Self::Compare];

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "单线程",
            Self::Multi => "多线程",
            Self::Compare => "对比",
        }
    }

    pub fn passes(self) -> &'static [Pass] {
        match self {
            Self::Single => &[Pass::Single],
            Self::Multi => &[Pass::Multi],
            Self::Compare => &[Pass::Single, Pass::Multi],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    Single,
    Multi,
}

impl Pass {
    pub fn index(self) -> usize {
        if self == Self::Single { 0 } else { 1 }
    }
    pub fn label(self) -> &'static str {
        ["单线程", "多线程"][self.index()]
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Options {
    pub mode: Mode,
    pub concurrency: usize,
    pub seconds: u64,
    pub cap_mb: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Compare,
            concurrency: 4,
            seconds: 5,
            cap_mb: 32,
        }
    }
}

impl Options {
    pub const DURATIONS: [u64; 5] = [3, 5, 10, 30, 60];
    pub const CAPS: [u64; 5] = [8, 32, 100, 512, 1000];

    pub fn target(self, source: Source) -> DownloadTarget {
        let bytes = match self.cap_mb {
            100 | 1000 => self.cap_mb * 1_000_000,
            8 | 32 | 512 => self.cap_mb * 1_048_576,
            _ => Self::default().cap_mb * 1_048_576,
        };
        if bytes > source.file_bytes
            && let Some(url) = source.large_file_url
        {
            return DownloadTarget {
                url,
                bytes: bytes.min(1_000_000_000),
            };
        }
        DownloadTarget {
            url: source.url,
            bytes: bytes.min(source.file_bytes),
        }
    }

    pub fn normalize(&mut self) {
        let default = Self::default();
        if ![2, 4, 8].contains(&self.concurrency) {
            self.concurrency = default.concurrency;
        }
        if !Self::DURATIONS.contains(&self.seconds) {
            self.seconds = default.seconds;
        }
        if !Self::CAPS.contains(&self.cap_mb) {
            self.cap_mb = default.cap_mb;
        }
    }
}

#[derive(Clone, Copy)]
pub struct DownloadTarget {
    pub url: &'static str,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub seconds: f64,
    pub speed: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Complete,
    Partial,
    Failed,
    Stopped,
}

#[derive(Debug)]
pub struct RoundResult {
    pub status: Status,
    pub seconds: f64,
    pub bytes: u64,
    pub connections: usize,
    pub successful: usize,
    pub latency_ms: Option<f64>,
    pub samples: Vec<Sample>,
    pub errors: Vec<String>,
}

impl RoundResult {
    pub fn speed(&self) -> Option<f64> {
        (self.bytes > 0).then(|| self.bytes as f64 / self.seconds / 1_000_000.0)
    }
}

pub enum Event {
    Started {
        index: usize,
        pass: Pass,
        connections: usize,
    },
    Progress {
        sample: Sample,
        bytes: u64,
    },
    Result {
        index: usize,
        pass: Pass,
        result: RoundResult,
    },
    Finished {
        stopped: bool,
    },
    Error(String),
}

struct Connection {
    first: u64,
    last: u64,
    bytes: Cell<u64>,
    latency: Cell<Option<f64>>,
}

impl Connection {
    fn chunks(limit: u64, count: usize) -> Vec<Self> {
        let mut first = 0;
        (0..count as u64)
            .map(|index| {
                let size = limit / count as u64 + u64::from(index < limit % count as u64);
                let result = Self {
                    first,
                    last: first + size - 1,
                    bytes: Cell::new(0),
                    latency: Cell::new(None),
                };
                first += size;
                result
            })
            .collect()
    }

    fn accepts(&self, response: &reqwest::Response) -> bool {
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return false;
        }
        let headers = response.headers();
        let encoding_ok = headers
            .get(CONTENT_ENCODING)
            .is_none_or(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"));
        let prefix = format!("bytes {}-{}/", self.first, self.last);
        encoding_ok
            && headers
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix(&prefix))
                .is_some_and(|size| {
                    size == "*" || size.parse::<u64>().is_ok_and(|size| size > self.last)
                })
    }

    async fn transfer(&self, client: &Client, url: &str) -> Result<(), String> {
        let started = Instant::now();
        let mut response = client
            .get(url)
            .header(RANGE, format!("bytes={}-{}", self.first, self.last))
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|error| network_error(&error))?;
        let received_headers = started.elapsed().as_secs_f64() * 1000.0;
        if !self.accepts(&response) {
            return Err(
                if [StatusCode::OK, StatusCode::PARTIAL_CONTENT].contains(&response.status()) {
                    "下载源未返回预期的字节范围".to_owned()
                } else {
                    format!("HTTP {}", response.status().as_u16())
                },
            );
        }
        self.latency.set(Some(received_headers));
        let limit = self.last - self.first + 1;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| network_error(&error))?
        {
            self.bytes
                .set((self.bytes.get() + chunk.len() as u64).min(limit));
            if self.bytes.get() == limit {
                return Ok(());
            }
        }
        Err("下载数据提前结束".into())
    }
}

fn network_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "连接或下载超时".into()
    } else if error.is_connect() {
        "连接失败".into()
    } else {
        "下载请求失败".into()
    }
}

fn client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .http1_only()
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(5))
        .user_agent(concat!("Routebench/", env!("CARGO_PKG_VERSION")))
        .build()
}

async fn measure(
    client: &Client,
    url: &str,
    connections: usize,
    limit: u64,
    duration: Duration,
    stop: &mut watch::Receiver<bool>,
    mut on_progress: impl FnMut(Sample, u64),
) -> RoundResult {
    let started = Instant::now();
    let deadline = time::sleep_until(started + duration);
    tokio::pin!(deadline);
    let mut ticks = time::interval_at(
        started + Duration::from_millis(250),
        Duration::from_millis(250),
    );
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let states = Connection::chunks(limit, connections);
    let mut jobs: FuturesUnordered<_> = states
        .iter()
        .enumerate()
        .map(|(index, state)| async move { (index, state.transfer(client, url).await) })
        .collect();
    let mut errors = Vec::new();
    let mut failed = vec![false; connections];
    let mut samples = Vec::new();
    let mut last_time = 0.0;
    let mut last_bytes = 0;
    let total_bytes = || states.iter().map(|state| state.bytes.get()).sum::<u64>();
    let mut sample = |seconds: f64, bytes: u64| {
        let elapsed = seconds - last_time;
        if elapsed <= 0.0 {
            return;
        }
        let point = Sample {
            seconds,
            speed: (bytes - last_bytes) as f64 / elapsed / 1_000_000.0,
        };
        samples.push(point);
        on_progress(point, bytes);
        last_time = seconds;
        last_bytes = bytes;
    };
    let stopped = loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => break true,
            _ = &mut deadline => break false,
            _ = ticks.tick() => sample(started.elapsed().as_secs_f64(), total_bytes()),
            next = jobs.next() => {
                if let Some((index, Err(error))) = next {
                    failed[index] = true;
                    if !errors.contains(&error) { errors.push(error); }
                }
                if jobs.is_empty() { break false; }
            }
        }
    };
    drop(jobs);
    let seconds = started.elapsed().min(duration).as_secs_f64().max(0.001);
    let bytes = total_bytes();
    sample(seconds, bytes);
    let successful = states
        .iter()
        .zip(&failed)
        .filter(|(state, failed)| state.bytes.get() > 0 && !**failed)
        .count();
    let status = if stopped {
        Status::Stopped
    } else if bytes == 0 {
        Status::Failed
    } else if successful < connections {
        Status::Partial
    } else {
        Status::Complete
    };
    if !stopped && successful < connections && errors.is_empty() {
        errors.push("有连接在限时内未返回有效数据".into());
    }
    let mut latencies: Vec<f64> = states
        .iter()
        .filter_map(|state| state.latency.get())
        .collect();
    latencies.sort_by(f64::total_cmp);
    let latency_ms = (!latencies.is_empty())
        .then(|| (latencies[(latencies.len() - 1) / 2] + latencies[latencies.len() / 2]) / 2.0);
    RoundResult {
        status,
        seconds,
        bytes,
        connections,
        successful,
        latency_ms,
        samples,
        errors,
    }
}

pub struct Job {
    pub stop: watch::Sender<bool>,
    pub events: mpsc::Receiver<Event>,
}

pub fn start(
    indices: Vec<usize>,
    options: Options,
    wake: impl Fn() + Send + 'static,
) -> std::io::Result<Job> {
    let (sender, events) = mpsc::channel();
    let (stop, mut cancelled) = watch::channel(false);
    thread::Builder::new()
        .name("routebench-network".into())
        .spawn(move || {
            let post = |event| {
                let sent = sender.send(event).is_ok();
                if sent {
                    wake();
                }
                sent
            };
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(_) => {
                    post(Event::Error("无法启动测速引擎".into()));
                    return;
                }
            };
            runtime.block_on(async {
                let client = match client() {
                    Ok(client) => client,
                    Err(_) => {
                        post(Event::Error("无法初始化 HTTPS 客户端".into()));
                        return;
                    }
                };
                'batch: for index in indices {
                    let target = options.target(SOURCES[index]);
                    for &pass in options.mode.passes() {
                        if *cancelled.borrow() {
                            break 'batch;
                        }
                        let connections = if pass == Pass::Single {
                            1
                        } else {
                            options.concurrency
                        };
                        if !post(Event::Started {
                            index,
                            pass,
                            connections,
                        }) {
                            return;
                        }
                        let result = measure(
                            &client,
                            target.url,
                            connections,
                            target.bytes,
                            Duration::from_secs(options.seconds),
                            &mut cancelled,
                            |sample, bytes| {
                                post(Event::Progress { sample, bytes });
                            },
                        )
                        .await;
                        let stopped = result.status == Status::Stopped;
                        if !post(Event::Result {
                            index,
                            pass,
                            result,
                        }) {
                            return;
                        }
                        if stopped {
                            break 'batch;
                        }
                    }
                }
                post(Event::Finished {
                    stopped: *cancelled.borrow(),
                });
            });
        })?;
    Ok(Job { stop, events })
}

#[cfg(test)]
mod tests;
