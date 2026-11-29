use std::{
    f32::consts::PI,
    sync::{Arc, mpsc::TryRecvError},
};

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Pos2, Rect, RichText, Sense, Stroke, pos2,
    vec2,
};
use serde::{Deserialize, Serialize};

use crate::benchmark::{
    self, Event, Job, Mode, Options, Pass, RoundResult, SOURCES, Sample, Status,
};

const BLUE: Color32 = Color32::from_rgb(36, 102, 220);
const TEAL: Color32 = Color32::from_rgb(0, 121, 119);
const INK: Color32 = Color32::from_rgb(24, 39, 63);
const MUTED: Color32 = Color32::from_rgb(76, 93, 119);
const BORDER: Color32 = Color32::from_rgb(220, 227, 238);
const BACKGROUND: Color32 = Color32::from_rgb(244, 247, 252);
const RED: Color32 = Color32::from_rgb(161, 47, 42);
const AMBER: Color32 = Color32::from_rgb(136, 79, 18);
const GREEN: Color32 = Color32::from_rgb(23, 106, 78);

#[derive(Serialize, Deserialize)]
struct Settings {
    sources: Vec<String>,
    options: Options,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: ["tuna", "sjtu", "hkg"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            options: Options::default(),
        }
    }
}

#[cfg(target_os = "macos")]
fn previous_settings() -> Option<Settings> {
    use std::{io::Cursor, process::Command};
    let output = Command::new("/usr/bin/defaults")
        .args(["export", "local.routebench.mac", "-"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = plist::Value::from_reader(Cursor::new(output.stdout)).ok()?;
    let values = value.as_dictionary()?;
    let mut settings = Settings::default();
    if let Some(selected) = values.get("selected").and_then(plist::Value::as_array) {
        settings.sources = selected
            .iter()
            .filter_map(plist::Value::as_string)
            .map(str::to_owned)
            .collect();
    }
    settings.options.mode = match values.get("mode").and_then(plist::Value::as_string) {
        Some("single") => Mode::Single,
        Some("multi") => Mode::Multi,
        _ => Mode::Compare,
    };
    let number = |key| values.get(key).and_then(plist::Value::as_unsigned_integer);
    if let Some(value) = number("streams") {
        settings.options.concurrency = value as usize;
    }
    if let Some(value) = number("seconds") {
        settings.options.seconds = value;
    }
    if let Some(value) = number("megabytes") {
        settings.options.cap_mb = if value == 96 { 100 } else { value };
    }
    Some(settings)
}

#[cfg(not(target_os = "macos"))]
fn previous_settings() -> Option<Settings> {
    None
}

struct Live {
    index: usize,
    pass: Pass,
    connections: usize,
    bytes: u64,
    samples: Vec<Sample>,
}

pub struct Routebench {
    settings: Settings,
    job: Option<Job>,
    results: Vec<[Option<RoundResult>; 2]>,
    live: Option<Live>,
    last: Option<(usize, Pass)>,
    chart: Option<usize>,
    scale: f64,
    stopping: bool,
    notice: String,
    total: usize,
    finished: usize,
    failures: usize,
}

impl Routebench {
    pub fn new(context: &eframe::CreationContext<'_>) -> Self {
        let mut settings: Settings = context
            .storage
            .and_then(|storage| eframe::get_value(storage, "settings"))
            .or_else(previous_settings)
            .unwrap_or_default();
        settings.options.normalize();
        settings
            .sources
            .retain(|id| SOURCES.iter().any(|source| source.id == id));
        settings.sources.sort_unstable();
        settings.sources.dedup();

        let mut fonts = egui::FontDefinitions::default();
        let font = egui::FontData::from_static(include_bytes!("../assets/RoutebenchSansSC.otf"));
        fonts
            .font_data
            .insert("routebench-cjk".into(), Arc::new(font));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("routebench-cjk".into());
        }
        context.egui_ctx.set_fonts(fonts);
        context.egui_ctx.set_visuals(egui::Visuals::light());
        context.egui_ctx.global_style_mut(|style| {
            style.spacing.item_spacing = vec2(10.0, 8.0);
            style.spacing.interact_size.y = 27.0;
            style.visuals.override_text_color = Some(INK);
            style.visuals.selection.bg_fill = Color32::from_rgb(226, 237, 255);
            style.visuals.selection.stroke = Stroke::new(1.0, BLUE);
        });

        Self {
            settings,
            job: None,
            results: empty_results(),
            live: None,
            last: None,
            chart: None,
            scale: 100.0,
            stopping: false,
            notice: "尚未测速".into(),
            total: 0,
            finished: 0,
            failures: 0,
        }
    }

    fn is_selected(&self, index: usize) -> bool {
        self.settings
            .sources
            .iter()
            .any(|id| id == SOURCES[index].id)
    }

    fn start(&mut self, context: &egui::Context) {
        let indices: Vec<usize> = (0..SOURCES.len())
            .filter(|&index| self.is_selected(index))
            .collect();
        if indices.is_empty() || self.job.is_some() {
            return;
        }
        self.total = indices.len() * self.settings.options.mode.passes().len();
        let context = context.clone();
        match benchmark::start(indices, self.settings.options, move || {
            context.request_repaint()
        }) {
            Ok(job) => {
                self.job = Some(job);
                self.results = empty_results();
                self.live = None;
                self.last = None;
                self.scale = 100.0;
                self.finished = 0;
                self.failures = 0;
                self.progress_notice();
            }
            Err(_) => self.notice = "无法启动测速任务".into(),
        }
    }

    fn progress_notice(&mut self) {
        self.notice = if self.stopping {
            "正在停止…".into()
        } else {
            format!("正在测速 · {} / {} 轮", self.finished, self.total)
        };
    }

    fn drain_events(&mut self) {
        while let Some(job) = &self.job {
            match job.events.try_recv() {
                Ok(Event::Started {
                    index,
                    pass,
                    connections,
                }) => {
                    self.live = Some(Live {
                        index,
                        pass,
                        connections,
                        bytes: 0,
                        samples: Vec::new(),
                    });
                    self.scale = 100.0;
                }
                Ok(Event::Progress { sample, bytes }) => {
                    if let Some(live) = &mut self.live {
                        live.bytes = bytes;
                        live.samples.push(sample);
                        self.expand_scale(sample.speed);
                    }
                }
                Ok(Event::Result {
                    index,
                    pass,
                    result,
                }) => {
                    if let Some(speed) = result.speed() {
                        self.expand_scale(speed);
                    }
                    if result.status != Status::Stopped {
                        self.finished += 1;
                    }
                    if matches!(result.status, Status::Failed | Status::Partial) {
                        self.failures += 1;
                    }
                    self.results[index][pass.index()] = Some(result);
                    self.last = Some((index, pass));
                    self.live = None;
                    self.progress_notice();
                }
                Ok(Event::Finished { stopped }) => {
                    let label = if stopped { "已停止" } else { "测试结束" };
                    let errors = if self.failures == 0 {
                        String::new()
                    } else {
                        format!(" · {} 轮异常", self.failures)
                    };
                    self.notice =
                        format!("{label} · {} / {} 轮{errors}", self.finished, self.total);
                    self.job = None;
                    self.stopping = false;
                }
                Ok(Event::Error(error)) => {
                    self.notice = error;
                    self.job = None;
                    self.live = None;
                    self.stopping = false;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.notice = "测速任务意外停止".into();
                    self.job = None;
                    self.live = None;
                    self.stopping = false;
                }
            }
        }
    }

    fn expand_scale(&mut self, speed: f64) {
        while speed > self.scale {
            self.scale *= 2.0;
        }
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        let running = self.job.is_some();
        panel().show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), 239.0));
            ui.label(RichText::new("测试设置").size(16.0).strong());
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal(|ui| {
                    for mode in Mode::ALL {
                        ui.selectable_value(&mut self.settings.options.mode, mode, mode.label());
                    }
                });
                if self.settings.options.mode != Mode::Single {
                    choice(
                        ui,
                        "并发连接数",
                        &mut self.settings.options.concurrency,
                        &[2, 4, 8],
                        |v| v.to_string(),
                    );
                }
                choice(
                    ui,
                    "每轮最长时长",
                    &mut self.settings.options.seconds,
                    &Options::DURATIONS,
                    |v| format!("{v} 秒"),
                );
                choice(
                    ui,
                    "每轮下载上限",
                    &mut self.settings.options.cap_mb,
                    &Options::CAPS,
                    |v| match v {
                        100 => "100 MB".into(),
                        1000 => "1 GB".into(),
                        _ => format!("{v} MiB"),
                    },
                );
            });
            if self.settings.options.mode == Mode::Single {
                ui.add_space(34.0);
            }
            ui.add_space(22.0);
            let budget: u64 = SOURCES
                .iter()
                .enumerate()
                .filter(|(index, _)| self.is_selected(*index))
                .map(|(_, source)| self.settings.options.target(*source).bytes)
                .sum::<u64>()
                * self.settings.options.mode.passes().len() as u64;
            let budget_text = if budget == 0 {
                "请勾选要测试的下载源".into()
            } else {
                format!("预计最多下载 {}", bytes_text(budget))
            };
            ui.label(RichText::new(budget_text).size(12.0).color(MUTED));
            let width = ui.available_width();
            if let Some(job) = &self.job {
                let label = if self.stopping {
                    "正在停止…"
                } else {
                    "停止测速"
                };
                let pressed = ui
                    .add_enabled(
                        !self.stopping,
                        egui::Button::new(label).min_size(vec2(width, 34.0)),
                    )
                    .clicked();
                if pressed {
                    self.stopping = true;
                    let _ = job.stop.send(true);
                    self.progress_notice();
                }
            } else {
                let start =
                    egui::Button::new(RichText::new("开始测速").color(Color32::WHITE).strong())
                        .fill(BLUE)
                        .min_size(vec2(width, 34.0));
                if ui.add_enabled(budget > 0, start).clicked() {
                    self.start(ui.ctx());
                }
            }
            ui.label(RichText::new(&self.notice).size(12.0).color(MUTED));
        });
    }

    fn gauge_panel(&self, ui: &mut egui::Ui) {
        let mut speed = None;
        let mut phase = String::new();
        let mut color = BLUE;
        let context = if let Some(live) = &self.live {
            let source = SOURCES[live.index];
            color = pass_color(live.pass);
            if live.bytes > 0 {
                phase = "实时速度".into();
                speed = live.samples.last().map(|value| value.speed);
            } else {
                phase = "连接中".into();
            }
            format!(
                "{} · {} · {}",
                source.name,
                pass_text(live.pass, live.connections),
                bytes_text(live.bytes)
            )
        } else if let Some((index, pass)) = self.last {
            let result = self.results[index][pass.index()]
                .as_ref()
                .expect("last result");
            color = pass_color(pass);
            phase = match result.status {
                Status::Complete => format!("{}均速", pass.label()),
                Status::Partial => format!("{}均速 · 部分异常", pass.label()),
                Status::Failed => "测试失败".into(),
                Status::Stopped => "已停止".into(),
            };
            if result.status != Status::Stopped {
                speed = result.speed();
            }
            format!(
                "{} · {} · {:.2} 秒",
                SOURCES[index].name,
                pass_text(pass, result.connections),
                result.seconds
            )
        } else {
            if self.settings.sources.is_empty() {
                "勾选至少一个下载源".into()
            } else {
                "等待开始".into()
            }
        };
        panel().show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), 239.0));
            ui.label(RichText::new("下载速度").size(16.0).strong());
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::hover());
            let center = pos2(rect.center().x, rect.bottom() - 12.0);
            let radius = 143.0f32.min(rect.width() / 2.0 - 12.0);
            let painter = ui.painter();
            draw_arc(
                painter,
                center,
                radius,
                1.0,
                Color32::from_rgb(226, 233, 245),
            );
            if let Some(speed) = speed {
                draw_arc(
                    painter,
                    center,
                    radius,
                    (speed / self.scale).clamp(0.0, 1.0) as f32,
                    color,
                );
            }
            painter.text(
                center + vec2(0.0, -56.0),
                Align2::CENTER_CENTER,
                speed_text(speed),
                FontId::proportional(50.0),
                INK,
            );
            let unit = if phase.is_empty() {
                "MB/s".into()
            } else {
                format!("MB/s · {phase}")
            };
            painter.text(
                center + vec2(0.0, -20.0),
                Align2::CENTER_CENTER,
                unit,
                FontId::proportional(13.0),
                MUTED,
            );
            painter.text(
                center + vec2(-radius, 12.0),
                Align2::CENTER_TOP,
                "0",
                FontId::monospace(12.0),
                MUTED,
            );
            painter.text(
                center + vec2(radius, 12.0),
                Align2::CENTER_TOP,
                format!("{:.0}", self.scale),
                FontId::monospace(12.0),
                MUTED,
            );
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(context).color(MUTED));
            });
        });
    }

    fn sources_panel(&mut self, ui: &mut egui::Ui) {
        let running = self.job.is_some();
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("下载源").size(17.0).strong());
                ui.label(RichText::new(format!("已选 {} / {}", self.settings.sources.len(), SOURCES.len())).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let all = self.settings.sources.len() == SOURCES.len();
                    if ui.add_enabled(!running, egui::Button::new(if all { "取消全选" } else { "全选" }))
                        .clicked() {
                        self.settings.sources = if all { Vec::new() }
                            else { SOURCES.iter().map(|source| source.id.to_owned()).collect() };
                    }
                });
            });
            ui.separator();
            let width = ui.available_width();
            let source_width = (width - 440.0).max(200.0);
            egui::Grid::new("source-table").num_columns(5).spacing(vec2(10.0, 1.0))
                .min_col_width(0.0).striped(true).show(ui, |ui| {
                    for (header, width) in [
                        ("来源", source_width), ("延迟 · ms", 84.0), ("单线程 · MB/s", 115.0),
                        ("多线程 · MB/s", 115.0), ("状态", 86.0),
                    ] {
                        cell(ui, width, 25.0, |ui| {
                            let response = ui.label(RichText::new(header).size(12.0).strong().color(MUTED));
                            if header == "延迟 · ms" {
                                response.on_hover_text("HTTPS 下载请求到收到响应头的时间。多线程取中位数，对比优先显示单线程。");
                            }
                        });
                    }
                    ui.end_row();
                    for (index, source) in SOURCES.iter().enumerate() {
                        cell(ui, source_width, 34.0, |ui| {
                            let mut selected = self.is_selected(index);
                            if ui.add_enabled(!running, egui::Checkbox::new(&mut selected, source.name)).changed() {
                                if selected { self.settings.sources.push(source.id.to_owned()); }
                                else { self.settings.sources.retain(|id| id != source.id); }
                            }
                            ui.label(RichText::new(format!("{} · {}", source.region, source.provider)).size(12.0).color(MUTED));
                            if ui.small_button("曲线").on_hover_text(format!("查看{}的速度曲线", source.name)).clicked() {
                                self.chart = Some(index);
                            }
                        });
                        let active = self.live.as_ref().filter(|live| live.index == index);
                        let results = &self.results[index];
                        let latency = results.iter().flatten()
                            .filter(|result| result.status != Status::Stopped)
                            .find_map(|result| result.latency_ms);
                        cell(ui, 84.0, 34.0, |ui| {
                            let text = latency.map(|value| format!("{value:.0}"))
                                .unwrap_or_else(|| if active.is_some() { "测量中" } else { "—" }.into());
                            ui.label(RichText::new(text).monospace().color(if latency.is_some() {
                                INK
                            } else if active.is_some() { BLUE } else { MUTED }));
                        });
                        for pass in [Pass::Single, Pass::Multi] {
                            cell(ui, 115.0, 34.0, |ui| {
                                let live = active.filter(|live| live.pass == pass);
                                metric(ui, results[pass.index()].as_ref(), live);
                            });
                        }
                        cell(ui, 86.0, 34.0, |ui| {
                            let (label, color) = row_status(self.is_selected(index), running, active.is_some(), results,
                                self.settings.options.mode.passes().len());
                            ui.label(RichText::new(label).size(12.0).color(color));
                        });
                        ui.end_row();
                    }
                });
        });
    }

    fn speed_chart(&mut self, context: &egui::Context) {
        let Some(index) = self.chart else {
            return;
        };
        let mut open = true;
        egui::Window::new(format!("{} · 速度曲线", SOURCES[index].name))
            .open(&mut open)
            .id(egui::Id::unique("result-chart"))
            .collapsible(false)
            .default_width(495.0)
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(BLUE, "单线程");
                    ui.colored_label(TEAL, "多线程");
                });
                let series = [Pass::Single, Pass::Multi].map(|pass| {
                    let live = self
                        .live
                        .as_ref()
                        .filter(|live| live.index == index && live.pass == pass);
                    let points = live.map(|live| live.samples.as_slice()).unwrap_or_else(|| {
                        self.results[index][pass.index()]
                            .as_ref()
                            .map_or(&[], |result| result.samples.as_slice())
                    });
                    (pass, points)
                });
                if series.iter().all(|(_, points)| points.is_empty()) {
                    ui.vertical_centered(|ui| {
                        ui.add_space(75.0);
                        ui.label(RichText::new("暂无测速样本").color(MUTED));
                        ui.add_space(75.0);
                    });
                } else {
                    plot(ui, &series);
                }
                for result in self.results[index].iter().flatten() {
                    if !result.errors.is_empty() {
                        ui.label(RichText::new(result.errors.join("；")).color(MUTED));
                    }
                }
            });
        if !open {
            self.chart = None;
        }
    }
}

impl eframe::App for Routebench {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(egui::Margin::symmetric(25, 19))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new("线路测速").size(29.0).strong());
                                ui.add_space(6.0);
                                ui.horizontal_top(|ui| {
                                    ui.allocate_ui_with_layout(
                                        vec2(282.0, 0.0),
                                        Layout::top_down(Align::Min),
                                        |ui| self.settings_panel(ui),
                                    );
                                    let width = ui.available_width();
                                    ui.allocate_ui_with_layout(
                                        vec2(width, 0.0),
                                        Layout::top_down(Align::Min),
                                        |ui| self.gauge_panel(ui),
                                    );
                                });
                                ui.add_space(8.0);
                                self.sources_panel(ui);
                            });
                    });
            });
        self.speed_chart(ui.ctx());
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
    }
}

fn empty_results() -> Vec<[Option<RoundResult>; 2]> {
    SOURCES.iter().map(|_| [None, None]).collect()
}

fn panel() -> Frame {
    Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(14)
        .inner_margin(egui::Margin::same(17))
}

fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut T,
    choices: &[T],
    format: impl Fn(T) -> String,
) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            egui::ComboBox::from_id_salt(label)
                .width(85.0)
                .selected_text(format(*value))
                .show_ui(ui, |ui| {
                    for &option in choices {
                        ui.selectable_value(value, option, format(option));
                    }
                });
        });
    });
}

fn cell(ui: &mut egui::Ui, width: f32, height: f32, contents: impl FnOnce(&mut egui::Ui)) {
    let size = vec2(width, height);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_size(size);
        contents(ui);
    });
}

fn metric(ui: &mut egui::Ui, result: Option<&RoundResult>, active: Option<&Live>) {
    if let Some(live) = active {
        let label = if live.bytes == 0 {
            "连接中".into()
        } else {
            speed_text(live.samples.last().map(|p| p.speed))
        };
        ui.colored_label(BLUE, label);
        return;
    }
    let Some(result) = result else {
        ui.colored_label(MUTED, "—");
        return;
    };
    match result.status {
        Status::Complete | Status::Partial => {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    RichText::new(speed_text(result.speed()))
                        .strong()
                        .monospace(),
                );
                let detail = if result.status == Status::Partial {
                    format!(
                        "{:.2} 秒 · {}/{}",
                        result.seconds, result.successful, result.connections
                    )
                } else {
                    format!("{:.2} 秒", result.seconds)
                };
                ui.label(RichText::new(detail).size(11.0).color(MUTED));
            })
            .response
            .on_hover_text(result.errors.join("；"));
        }
        Status::Failed => {
            ui.colored_label(RED, "失败")
                .on_hover_text(result.errors.join("；"));
        }
        Status::Stopped => {
            ui.colored_label(MUTED, "已停止");
        }
    }
}

fn row_status(
    selected: bool,
    running: bool,
    active: bool,
    results: &[Option<RoundResult>; 2],
    passes: usize,
) -> (&'static str, Color32) {
    let completed: Vec<_> = results
        .iter()
        .flatten()
        .map(|result| result.status)
        .collect();
    if active {
        ("测试中", BLUE)
    } else if selected && running && completed.len() < passes {
        ("排队中", MUTED)
    } else if completed.is_empty() {
        (if selected { "待测" } else { "—" }, MUTED)
    } else if completed.contains(&Status::Stopped) {
        ("已停止", MUTED)
    } else if completed.iter().all(|&status| status == Status::Failed) {
        ("测试失败", RED)
    } else if completed
        .iter()
        .any(|status| matches!(status, Status::Partial | Status::Failed))
    {
        ("部分异常", AMBER)
    } else {
        ("已完成", GREEN)
    }
}

fn pass_color(pass: Pass) -> Color32 {
    if pass == Pass::Single { BLUE } else { TEAL }
}

fn pass_text(pass: Pass, connections: usize) -> String {
    if pass == Pass::Single {
        pass.label().into()
    } else {
        format!("{}（{connections} 并发）", pass.label())
    }
}

fn bytes_text(bytes: u64) -> String {
    if bytes == 0 {
        "0 KiB".into()
    } else if bytes < 1_048_576 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    }
}

fn speed_text(speed: Option<f64>) -> String {
    match speed {
        Some(value) if value > 0.0 && value < 1.0 => format!("{value:.2}"),
        Some(value) => format!("{value:.1}"),
        None => "—".into(),
    }
}

fn draw_arc(painter: &egui::Painter, center: Pos2, radius: f32, fraction: f32, color: Color32) {
    if fraction <= 0.0 || radius <= 0.0 {
        return;
    }
    let steps = (fraction * 72.0).ceil() as usize;
    let points: Vec<_> = (0..=steps)
        .map(|step| {
            let angle = PI * (1.0 + fraction * step as f32 / steps as f32);
            center + radius * vec2(angle.cos(), angle.sin())
        })
        .collect();
    painter.circle_filled(points[0], 8.0, color);
    painter.circle_filled(points[steps], 8.0, color);
    painter.add(egui::Shape::line(points, Stroke::new(16.0, color)));
}

fn plot(ui: &mut egui::Ui, series: &[(Pass, &[Sample]); 2]) {
    let width = ui.available_width().max(360.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 185.0), Sense::hover());
    let plot = Rect::from_min_max(
        rect.left_top() + vec2(43.0, 10.0),
        rect.right_bottom() - vec2(14.0, 23.0),
    );
    let duration = series
        .iter()
        .flat_map(|(_, points)| *points)
        .map(|point| point.seconds)
        .fold(1.0, f64::max)
        .ceil();
    let max_speed = series
        .iter()
        .flat_map(|(_, points)| *points)
        .map(|point| point.speed)
        .fold(1.0, f64::max);
    let base = 10.0f64.powf((max_speed / 3.0).log10().floor());
    let step = (max_speed / 3.0 / base).ceil() * base;
    let max_speed = 3.0 * step;
    let painter = ui.painter();
    for index in 0..=3 {
        let y = plot.bottom() - plot.height() * index as f32 / 3.0;
        painter.hline(plot.x_range(), y, Stroke::new(1.0, BORDER));
        painter.text(
            pos2(plot.left() - 5.0, y),
            Align2::RIGHT_CENTER,
            format!("{:.1}", step * index as f64),
            FontId::monospace(11.0),
            MUTED,
        );
    }
    painter.text(
        plot.left_bottom() + vec2(0.0, 5.0),
        Align2::LEFT_TOP,
        "0 s",
        FontId::monospace(11.0),
        MUTED,
    );
    painter.text(
        plot.right_bottom() + vec2(0.0, 5.0),
        Align2::RIGHT_TOP,
        format!("{duration:.0} s"),
        FontId::monospace(11.0),
        MUTED,
    );
    for (pass, points) in series {
        let coordinates: Vec<_> = points
            .iter()
            .map(|point| {
                pos2(
                    plot.left() + plot.width() * (point.seconds / duration) as f32,
                    plot.bottom() - plot.height() * (point.speed / max_speed) as f32,
                )
            })
            .collect();
        if let Some(&last) = coordinates.last() {
            painter.circle_filled(last, 3.5, pass_color(*pass));
            if coordinates.len() > 1 {
                painter.add(egui::Shape::line(
                    coordinates,
                    Stroke::new(2.2, pass_color(*pass)),
                ));
            }
        }
    }
}
