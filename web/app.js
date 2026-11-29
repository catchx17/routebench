"use strict";

const $ = (selector) => document.querySelector(selector);
const mib = 1024 * 1024;
const settings = $("#settings-form");
const sourceForm = $("#source-form");
const dialog = $("#source-dialog");
const table = $("#sources");
const start = $("#start");
const stop = $("#stop");
const selectAll = $("#select-all");
const labels = {single: "单连接", multi: "多连接"};
const colors = {single: "#2464e2", multi: "#007d76"};

let builtIn = [];
let custom = [];
let selected = new Set(["hkg", "tyo", "sin"]);
let rowElements = new Map();
let job = null;
let focused = null;
let busy = false;
let ready = false;
let operation = 0;
let saved;

try {
  saved = JSON.parse(localStorage.getItem("routebench") || "{}") ?? {};
} catch {
  saved = {};
}
if (Array.isArray(saved.custom)) {
  custom = saved.custom.filter((item) =>
    item && typeof item.id === "string" && typeof item.url === "string" && typeof item.name === "string");
}
if (Array.isArray(saved.selected)) selected = new Set(saved.selected);
for (const id of ["streams", "seconds", "cap"]) {
  const select = $("#" + id);
  if (Array.from(select.options).some((option) => option.value === saved[id])) select.value = saved[id];
}
for (const input of settings.elements.mode) {
  if (saved.mode === input.value) input.checked = true;
}

function sources() {
  return [...builtIn, ...custom];
}

function running() {
  return job?.state === "running" || job?.state === "stopping";
}

function save() {
  try {
    localStorage.setItem("routebench", JSON.stringify({
      custom, selected: [...selected], mode: settings.elements.mode.value,
      streams: $("#streams").value, seconds: $("#seconds").value, cap: $("#cap").value,
    }));
  } catch {
    // The current session can still run with browser storage disabled.
  }
}

function textElement(tag, className, content) {
  const element = document.createElement(tag);
  element.className = className;
  element.textContent = content;
  return element;
}

function populate() {
  rowElements = new Map();
  table.replaceChildren();
  for (const source of sources()) {
    const row = document.createElement("tr");
    const cell = row.insertCell();
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.setAttribute("aria-label", "选择" + source.name);
    cell.append(checkbox);
    checkbox.addEventListener("change", () => {
      if (checkbox.checked) selected.add(source.id);
      else selected.delete(source.id);
      save();
      render();
    });

    const infoCell = row.insertCell();
    const info = textElement("div", "source-info", "");
    const name = textElement("button", "source-name", source.name);
    name.type = "button";
    name.title = source.name + " · " + new URL(source.url).hostname;
    name.setAttribute("aria-controls", "chart");
    name.addEventListener("click", () => {
      focused = source.id;
      render();
      if (!isChartVisible()) $("#chart-title").scrollIntoView({block: "center"});
    });
    info.append(name);
    let remove = null;
    if (source.region === "自定义") {
      remove = textElement("button", "remove", "×");
      remove.type = "button";
      remove.title = "移除" + source.name;
      remove.setAttribute("aria-label", remove.title);
      remove.addEventListener("click", () => {
        custom = custom.filter((item) => item.id !== source.id);
        selected.delete(source.id);
        if (focused === source.id) focused = null;
        save();
        populate();
        render();
        $("#add").focus();
      });
      info.append(remove);
    }
    const meta = [source.region, source.provider || new URL(source.url).hostname].join(" · ");
    infoCell.append(info, textElement("span", "source-meta", meta));
    rowElements.set(source.id, {
      row, name, checkbox, remove,
      metrics: [row.insertCell(), row.insertCell(), row.insertCell()],
    });
    table.append(row);
  }
}

function isChartVisible() {
  const bounds = $("#chart").getBoundingClientRect();
  return bounds.top < window.innerHeight && bounds.bottom > 0;
}

function formatBytes(bytes) {
  if (bytes < mib) return (bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0) + " KiB";
  return (bytes / mib).toFixed(bytes % mib ? 1 : 0) + " MiB";
}

function setMetric(cell, text, state = "", detail = "", title = "") {
  const signature = JSON.stringify([text, state, detail, title]);
  if (signature === cell.dataset.value) return;
  cell.dataset.value = signature;
  cell.className = "metric " + state;
  cell.textContent = text;
  cell.title = title;
  if (detail) cell.append(textElement("small", "", detail));
}

function renderResult(cell, result, active, queued) {
  if (active) {
    const samples = active.samples;
    const current = samples[samples.length - 1];
    setMetric(cell, current ? current.mbps.toFixed(1) : "连接中", "running",
      current ? "测试中" : "", formatBytes(active.bytes));
  } else if (!result) {
    setMetric(cell, queued ? "待测" : "—", "empty");
  } else {
    const title = [result.reason, formatBytes(result.bytes), result.seconds + " 秒", ...result.errors].join(" · ");
    if (result.state === "error") setMetric(cell, "失败", "error", result.errors[0] || result.reason, title);
    else if (result.state === "cancelled") setMetric(cell, "已停止", "empty", "", title);
    else setMetric(cell, result.mbps.toFixed(1), result.state,
      result.state === "partial" ? result.successful + "/" + result.streams + " 连接" : "", title);
  }
}

function showTool() {
  const hash = location.hash.slice(1);
  if (hash === "top") return;
  const tool = ["speed", "latency", "ip"].includes(hash) ? hash : "speed";
  for (const element of document.querySelectorAll("[data-view]")) {
    element.hidden = element.dataset.view !== tool;
  }
  for (const link of document.querySelectorAll("[data-tool]")) {
    if (link.dataset.tool === tool) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  document.title = "Routebench · " + {speed: "网络测速", latency: "延迟检测", ip: "IP 出口"}[tool];
  window.scrollTo(0, 0);
  render();
}

function activeRound() {
  if (job?.active) return job.active;
  if (job?.state !== "running" || job.completed === job.total) return null;
  const index = Math.floor(job.completed / job.modes.length);
  const mode = job.modes[job.completed % job.modes.length];
  return {index, mode, bytes: 0, samples: []};
}

function render() {
  const locked = busy || running();
  const total = sources().length;
  const count = sources().filter((source) => selected.has(source.id)).length;
  const mode = settings.elements.mode.value;
  const rounds = mode === "compare" ? 2 : 1;
  $("#configuration").disabled = locked;
  $("#streams").disabled = mode === "single";
  $("#add").disabled = !ready || locked || total >= 24;
  start.hidden = running();
  start.disabled = !ready || locked || count === 0;
  stop.hidden = !running();
  stop.disabled = busy || job?.state === "stopping";
  stop.textContent = job?.state === "stopping" ? "正在停止…" : "停止测速";
  selectAll.disabled = !total || locked;
  selectAll.checked = total > 0 && count === total;
  selectAll.indeterminate = count > 0 && count < total;
  $("#selection").textContent = "已选 " + count + " / " + total + " 个测点";
  $("#budget").textContent = count
    ? "预计最多下载 " + formatBytes(count * rounds * Number($("#cap").value) * mib)
    : "请勾选要测试的测点";

  const round = activeRound();
  const activeRow = job?.rows[round?.index];
  const inspected = focused ?? activeRow?.source.id ?? (
    job ? [...job.rows].reverse().find((row) => Object.values(row.results).some(Boolean))?.source.id : null
  );
  const mapped = new Map(job?.rows.map((row) => [row.source.id, row]) ?? []);
  for (const [id, elements] of rowElements) {
    const row = mapped.get(id);
    const active = id === activeRow?.source.id ? round : null;
    elements.checkbox.checked = selected.has(id);
    elements.checkbox.disabled = locked;
    elements.row.dataset.focused = String(id === inspected);
    elements.name.setAttribute("aria-pressed", String(id === inspected));
    if (elements.remove) elements.remove.disabled = locked;
    for (const [index, key] of ["single", "multi"].entries()) {
      const queued = running() && row && job.modes.includes(key);
      renderResult(elements.metrics[index], row?.results[key], active?.mode === key ? active : null, queued);
    }
    const response = row?.results.single?.ttfb_ms ?? row?.results.multi?.ttfb_ms ?? null;
    setMetric(elements.metrics[2], response === null ? "—" : response + " ms", response === null ? "empty" : "");
  }

  $("#export").disabled = locked || !job?.rows.some((row) => Object.values(row.results).some(Boolean));
  if (!$("#notice").dataset.error) {
    let message = ready ? "尚未测速" : "";
    if (job) {
      const progress = job.completed + " / " + job.total + " 轮";
      const errors = job.rows.flatMap((row) => Object.values(row.results))
        .filter((result) => ["error", "partial"].includes(result?.state)).length;
      const label = {running: "正在测速", stopping: "正在停止", done: "测试完成", cancelled: "已停止", error: job.error}[job.state];
      message = label + " · " + progress + (job.state === "done" && errors ? " · " + errors + " 轮有异常" : "");
    }
    if ($("#notice").textContent !== message) $("#notice").textContent = message;
  }
  renderChart(mapped.get(inspected), activeRow?.source.id === inspected ? round : null, inspected);
}

function renderChart(row, active, inspected) {
  const caption = $("#chart-caption");
  const sourceTag = $("#chart-source");
  const namedSource = sources().find((source) => source.id === inspected);
  sourceTag.textContent = namedSource?.name ?? "";
  sourceTag.hidden = !namedSource;
  for (const key of ["single", "multi"]) {
    const current = active?.mode === key ? active.samples.at(-1)?.mbps : null;
    const result = row?.results[key];
    const speed = current ?? (result?.state === "cancelled" ? null : result?.mbps);
    $("#stat-" + key).textContent = speed?.toFixed(1) ?? "—";
  }
  $("#stat-response").textContent = row?.results.single?.ttfb_ms ?? row?.results.multi?.ttfb_ms ?? "—";

  const series = Object.entries(labels).map(([key, label]) => ({
    label, color: colors[key],
    points: (active?.mode === key ? active.samples : row?.results[key]?.samples) ?? [],
  })).filter((item) => item.points.length > 0);
  if (row) {
    const resultNote = Object.values(row.results).filter((result) =>
      result && ["error", "partial"].includes(result.state)).map((result) => result.errors[0] || result.reason);
    const completed = Object.entries(row.results).flatMap(([key, result]) =>
      result?.bytes ? [labels[key] + " " + formatBytes(result.bytes) + " / " + result.seconds.toFixed(2) + " 秒"] : []);
    const note = active ? labels[active.mode] + " · " + formatBytes(active.bytes) :
      (completed.join(" · ") || "暂无速度样本");
    caption.textContent = [note, ...new Set(resultNote)].join(" · ");
  } else {
    caption.textContent = namedSource ? namedSource.name + " · 暂无测试记录" :
      "开始测速后显示曲线，也可点击测点查看结果。";
  }

  const canvas = $("#chart");
  canvas.setAttribute("aria-label", ["下载速度曲线", namedSource?.name, caption.textContent].filter(Boolean).join("。"));
  const {width, height} = canvas.getBoundingClientRect();
  if (!width || !height) return;
  const ratio = window.devicePixelRatio || 1;
  canvas.width = Math.round(width * ratio);
  canvas.height = Math.round(height * ratio);
  const chart = canvas.getContext("2d");
  chart.scale(ratio, ratio);
  const points = series.flatMap((item) => item.points);
  const peak = Math.max(1, ...points.map((point) => point.mbps));
  const magnitude = 10 ** Math.floor(Math.log10(peak / 3));
  const tick = Math.ceil(peak / 3 / magnitude) * magnitude;
  const maxSpeed = 3 * tick;
  const duration = Math.max(1, Math.ceil(Math.max(0, ...points.map((point) => point.seconds)) * 2) / 2);
  const left = 53, right = width - 13, top = 15, bottom = height - 23;
  const x = (seconds) => left + (right - left) * seconds / duration;
  const y = (speed) => bottom - (bottom - top) * speed / maxSpeed;
  chart.font = "12px ui-monospace, monospace";
  chart.fillStyle = "#53647c";
  chart.strokeStyle = "#d7e4f3";
  chart.textAlign = "right";
  chart.textBaseline = "middle";
  for (let i = 0; i <= 3; i++) {
    const height = y(i * tick);
    chart.beginPath();
    chart.moveTo(left, height);
    chart.lineTo(right, height);
    chart.stroke();
    chart.fillText(points.length ? (i * tick).toLocaleString("en-US", {maximumFractionDigits: 2}) :
      (i === 3 ? "Mbps" : i === 0 ? "0" : ""), left - 8, height);
  }
  chart.textBaseline = "bottom";
  chart.textAlign = "left";
  chart.fillText("0 s", left, height - 1);
  if (points.length) {
    chart.textAlign = "right";
    chart.fillText(duration + " s", right, height - 1);
  }
  for (const item of series) {
    const first = item.points[0];
    const last = item.points.at(-1);
    if (item.points.length > 1) {
      const fill = chart.createLinearGradient(0, top, 0, bottom);
      fill.addColorStop(0, item.color + "23");
      fill.addColorStop(1, item.color + "03");
      chart.beginPath();
      chart.moveTo(x(first.seconds), bottom);
      for (const point of item.points) chart.lineTo(x(point.seconds), y(point.mbps));
      chart.lineTo(x(last.seconds), bottom);
      chart.closePath();
      chart.fillStyle = fill;
      chart.fill();
    }
    chart.beginPath();
    chart.lineWidth = 2.3;
    chart.strokeStyle = chart.fillStyle = item.color;
    for (const [index, point] of item.points.entries()) {
      chart[index === 0 ? "moveTo" : "lineTo"](x(point.seconds), y(point.mbps));
    }
    chart.stroke();
    chart.beginPath();
    chart.arc(x(last.seconds), y(last.mbps), 3, 0, Math.PI * 2);
    chart.fill();
  }
}

async function request(path, body) {
  const options = {cache: "no-store", signal: AbortSignal.timeout(5000)};
  if (body !== undefined) {
    options.method = "POST";
    options.headers = {"Content-Type": "application/json"};
    options.body = JSON.stringify(body);
  }
  const response = await fetch(path, options);
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || "请求失败");
  return data;
}

function noticeError(error, connection = false) {
  $("#notice").dataset.error = connection ? "connection" : "true";
  $("#notice").textContent = error;
}
function clearNotice() {
  delete $("#notice").dataset.error;
  $("#notice").textContent = "";
}

async function updateJob(path, data) {
  operation++;
  busy = true;
  clearNotice();
  render();
  try {
    const response = await request(path, data);
    job = response;
    if (path === "/api/job") focused = null;
  } catch (error) {
    noticeError(error.message === "Failed to fetch" ? "无法连接本机测速服务" : error.message);
  } finally {
    busy = false;
    render();
  }
}

async function poll() {
  const version = operation;
  try {
    if (!busy) {
      if (!ready) {
        builtIn = await request("/api/sources");
        populate();
        populateLatency();
        ready = true;
      }
      const response = await request("/api/job");
      if (version === operation && !busy) {
        if (job?.id !== response?.id) focused = null;
        job = response;
        if ($("#notice").dataset.error === "connection") clearNotice();
        render();
      }
    }
  } catch {
    if (version === operation && !busy) noticeError("无法连接本机测速服务，正在重试…", true);
  } finally {
    window.setTimeout(poll, running() ? 300 : 1500);
  }
}

function populateLatency() {
  const table = $("#latency-results");
  table.replaceChildren();
  for (const source of builtIn) {
    const row = table.insertRow();
    row.dataset.source = source.id;
    const name = row.insertCell();
    name.append(document.createTextNode(source.name), textElement("span", "source-meta", source.region));
    for (let column = 0; column < 3; column++) setMetric(row.insertCell(), "—", "empty");
  }
  $("#latency-start").disabled = !builtIn.length;
}

async function probeLatency(url) {
  const startTime = performance.now();
  try {
    const response = await fetch(url, {
      method: "HEAD", cache: "no-store", credentials: "omit",
      signal: AbortSignal.timeout(4500),
    });
    return response.ok ? performance.now() - startTime : null;
  } catch {
    return null;
  }
}

$("#latency-start").addEventListener("click", async (event) => {
  const button = event.currentTarget;
  const notice = $("#latency-notice");
  button.disabled = true;
  button.textContent = "正在检测…";
  let completed = 0;
  const rows = new Map(Array.from($("#latency-results").rows, (row) => [row.dataset.source, row]));
  const progress = () => "已检测 " + completed + " / " + builtIn.length + " 个节点";
  notice.textContent = progress();
  for (const row of rows.values()) {
    setMetric(row.cells[1], "检测中", "running");
    setMetric(row.cells[2], "—", "empty");
    setMetric(row.cells[3], "—", "empty");
  }
  await Promise.all(builtIn.map(async (source) => {
    const values = [];
    for (let attempt = 0; attempt < 3; attempt++) {
      const elapsed = await probeLatency(source.url);
      if (elapsed !== null) values.push(elapsed);
    }
    values.sort((a, b) => a - b);
    const {cells} = rows.get(source.id);
    if (values.length) {
      const median = (values[Math.floor((values.length - 1) / 2)] + values[Math.floor(values.length / 2)]) / 2;
      setMetric(cells[1], Math.round(median) + " ms");
      setMetric(cells[2], Math.round(values[0]) + "–" + Math.round(values.at(-1)) + " ms");
    } else {
      setMetric(cells[1], "未响应", "error");
    }
    setMetric(cells[3], values.length + " / 3", values.length < 3 ? "partial" : "");
    completed++;
    notice.textContent = progress();
  }));
  button.textContent = "重新检测";
  button.disabled = false;
});

const ipEndpoints = {
  ipv4: "https://api.ipify.org?format=json",
  ipv6: "https://api6.ipify.org?format=json",
};

async function probeIP(family, endpoint) {
  const result = $("#" + family + "-result");
  const copy = $('[data-copy-ip="' + family + '"]');
  result.textContent = "检测中";
  result.dataset.empty = "";
  delete copy.dataset.value;
  copy.disabled = true;
  try {
    const response = await fetch(endpoint, {
      cache: "no-store", credentials: "omit", signal: AbortSignal.timeout(6000),
    });
    if (!response.ok) throw new Error("Lookup failed");
    const {ip} = await response.json();
    const address = family === "ipv4" ? /^(?:\d{1,3}\.){3}\d{1,3}$/ : /^[\da-f]*:[\da-f:.]+$/i;
    if (typeof ip !== "string" || !address.test(ip)) throw new Error("Invalid address");
    result.textContent = ip;
    delete result.dataset.empty;
    copy.dataset.value = ip;
    copy.disabled = false;
    return true;
  } catch {
    result.textContent = "未检测到";
    return false;
  }
}

$("#ip-start").addEventListener("click", async (event) => {
  const button = event.currentTarget;
  const notice = $("#ip-notice");
  button.disabled = true;
  delete notice.dataset.error;
  notice.textContent = "正在检测公网地址…";
  const found = await Promise.all(Object.entries(ipEndpoints).map(([family, endpoint]) => probeIP(family, endpoint)));
  const count = found.filter(Boolean).length;
  if (!count) notice.dataset.error = "";
  notice.textContent = ["未获取到公网地址，请重试。", "已检测到一种公网地址。", "IPv4 与 IPv6 地址已获取。"][count];
  button.textContent = "重新检测";
  button.disabled = false;
});

for (const button of document.querySelectorAll("[data-copy-ip]")) {
  button.addEventListener("click", async () => {
    const notice = $("#ip-notice");
    try {
      await navigator.clipboard.writeText(button.dataset.value);
      delete notice.dataset.error;
      notice.textContent = "已复制 " + button.dataset.copyIp.replace("ipv", "IPv") + "。";
    } catch {
      notice.dataset.error = "";
      notice.textContent = "复制失败，可选中地址手动复制。";
    }
  });
}

settings.addEventListener("change", () => { save(); render(); });
settings.addEventListener("submit", (event) => {
  event.preventDefault();
  if (start.disabled) return;
  updateJob("/api/job", {
    targets: sources().filter((source) => selected.has(source.id)).map((source) => ({
      id: source.id, name: source.name, url: source.url,
    })),
    mode: settings.elements.mode.value, streams: Number($("#streams").value),
    seconds: Number($("#seconds").value), cap: Number($("#cap").value),
  });
});
stop.addEventListener("click", () => updateJob("/api/stop", {}));
selectAll.addEventListener("change", () => {
  selected = new Set(selectAll.checked ? sources().map((source) => source.id) : []);
  save();
  render();
});
$("#add").addEventListener("click", () => {
  sourceForm.reset();
  $("#source-url").setCustomValidity("");
  $("#source-name").setCustomValidity("");
  dialog.showModal();
});
$("#close-dialog").addEventListener("click", () => dialog.close());
$("#source-url").addEventListener("input", (event) => event.target.setCustomValidity(""));
$("#source-name").addEventListener("input", (event) => event.target.setCustomValidity(""));
sourceForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (running() || busy || sources().length >= 24) return;
  const input = $("#source-name");
  const name = input.value.trim();
  if (!name) {
    input.setCustomValidity("请输入来源名称");
    input.reportValidity();
    return;
  }
  const urlInput = $("#source-url");
  let url;
  try { url = new URL(urlInput.value.trim()); } catch { /* Validated below. */ }
  if (!url || !["http:", "https:"].includes(url.protocol) || url.username || url.password || url.port === "0") {
    urlInput.setCustomValidity("请输入没有登录凭据的 HTTP 或 HTTPS 文件直链");
    urlInput.reportValidity();
    return;
  }
  url.hash = "";
  const source = {id: crypto.randomUUID(), name, url: url.href, region: "自定义"};
  custom.push(source);
  selected.add(source.id);
  save();
  dialog.close();
  populate();
  render();
});

function csvCell(value) {
  let text = String(value ?? "");
  if (typeof value === "string" && /^[\s]*[=+\-@]/.test(text)) text = "'" + text;
  return '"' + text.replaceAll('"', '""') + '"';
}

$("#export").addEventListener("click", () => {
  const data = [["测点", "地区", "来源地址", "模式", "计划连接数", "有效连接数", "下载 Mbps",
    "HTTP 首字节 ms", "下载字节", "秒", "结束原因", "异常"]];
  for (const row of job.rows) {
    for (const [mode, result] of Object.entries(row.results)) {
      if (!result) continue;
      data.push([row.source.name, row.source.region, row.source.url, labels[mode],
        result.streams, result.successful, result.mbps, result.ttfb_ms, result.bytes,
        result.seconds, result.reason, result.errors.join("；")]);
    }
  }
  const file = new Blob(["\uFEFF", data.map((line) => line.map(csvCell).join(",")).join("\r\n")],
    {type: "text/csv;charset=utf-8"});
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = "routebench-" + new Date().toISOString().replace(/[:.]/g, "-") + ".csv";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
});

window.addEventListener("resize", render);
window.addEventListener("hashchange", showTool);
showTool();
poll();
