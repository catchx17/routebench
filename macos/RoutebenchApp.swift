import Charts
import SwiftUI

@MainActor
final class BenchmarkModel: ObservableObject {
    struct Round {
        let id = UUID()
        let source: DownloadSource
        let mode: DownloadMode
        let connections: Int
        var bytes = 0
        var samples: [SpeedSample] = []
    }

    struct Completed {
        let round: Round
        let result: DownloadResult
    }

    let sources = DownloadSource.builtIn
    private let defaults = UserDefaults.standard
    @Published var selected: Set<String> = [] {
        didSet { defaults.set(selected.sorted(), forKey: "selected") }
    }
    @Published var mode: DownloadMode = .compare {
        didSet { defaults.set(mode.rawValue, forKey: "mode") }
    }
    @Published var streams = 4 {
        didSet { defaults.set(streams, forKey: "streams") }
    }
    @Published var seconds = 5 {
        didSet { defaults.set(seconds, forKey: "seconds") }
    }
    @Published var megabytes = 32 {
        didSet { defaults.set(megabytes, forKey: "megabytes") }
    }
    @Published var inspected: DownloadSource?
    @Published private(set) var live: Round?
    @Published private(set) var last: Completed?
    @Published private(set) var scale = 100
    @Published private(set) var running = false
    @Published private(set) var stopping = false
    @Published private(set) var notice = "尚未测速"
    @Published private(set) var results: [String: [DownloadMode: DownloadResult]] = [:]
    private var task: Task<Void, Never>?
    private var batch: Set<String> = []

    init() {
        selected = Set(defaults.stringArray(forKey: "selected") ?? ["tuna", "sjtu", "hkg"])
            .intersection(sources.map(\.id))
        mode = defaults.string(forKey: "mode").flatMap(DownloadMode.init(rawValue:)) ?? .compare
        streams = saved("streams", options: [2, 4, 8], fallback: 4)
        seconds = saved("seconds", options: [3, 5, 10], fallback: 5)
        megabytes = defaults.integer(forKey: "megabytes") == 96 ? 100 :
            saved("megabytes", options: [8, 32, 100], fallback: 32)
    }

    private func saved(_ key: String, options: [Int], fallback: Int) -> Int {
        let value = defaults.integer(forKey: key)
        return options.contains(value) ? value : fallback
    }

    private var roundByteLimit: Int { megabytes == 100 ? 100_000_000 : megabytes * 1_048_576 }

    var budget: Int {
        sources.filter { selected.contains($0.id) }.reduce(0) {
            $0 + min($1.fileBytes, roundByteLimit)
        } * mode.rounds.count
    }

    func selectAll() {
        selected = selected.count == sources.count ? [] : Set(sources.map(\.id))
    }

    func start() {
        guard !running, !selected.isEmpty else { return }
        let chosen = sources.filter { selected.contains($0.id) }
        let rounds = mode.rounds
        let count = streams
        let duration = seconds
        let cap = roundByteLimit
        let total = chosen.count * rounds.count
        batch = Set(chosen.map(\.id))
        results = [:]
        last = nil
        scale = 100
        running = true
        notice = "正在测速 · 0 / \(total) 轮"
        task = Task { [self] in
            var finished = 0
            var failures = 0
            session: for source in chosen {
                for mode in rounds {
                    if Task.isCancelled { break session }
                    let round = Round(source: source, mode: mode, connections: mode == .single ? 1 : count)
                    live = round
                    scale = 100
                    let result = await DownloadRound(source: source, connections: round.connections,
                        limit: cap, duration: duration) { [weak self] point, bytes in
                            Task { @MainActor in
                                self?.sample(round.id, point: point, bytes: bytes)
                            }
                        }.run()
                    results[source.id, default: [:]][mode] = result
                    last = Completed(round: round, result: result)
                    live = nil
                    if let speed = result.speed { expandScale(for: speed) }
                    if result.status == .stopped { break session }
                    finished += 1
                    if result.status == .failed || result.status == .partial { failures += 1 }
                    notice = "正在测速 · \(finished) / \(total) 轮"
                }
            }
            let stopped = Task.isCancelled
            running = false
            stopping = false
            task = nil
            let suffix = failures == 0 ? "" : " · \(failures) 轮异常"
            notice = "\(stopped ? "已停止" : "测试结束") · \(finished) / \(total) 轮" + suffix
        }
    }

    private func sample(_ id: UUID, point: SpeedSample, bytes: Int) {
        guard var round = live, round.id == id,
              point.seconds > (round.samples.last?.seconds ?? 0) else { return }
        round.bytes = bytes
        round.samples.append(point)
        live = round
        expandScale(for: point.speed)
    }

    private func expandScale(for speed: Double) {
        while speed > Double(scale) { scale *= 2 }
    }

    func stop() {
        guard running, !stopping else { return }
        stopping = true
        notice = "正在停止…"
        task?.cancel()
    }

    func rowStatus(_ source: DownloadSource) -> (String, Color) {
        if live?.source.id == source.id { return ("测试中", .accentColor) }
        let tests = Array(results[source.id, default: [:]].values)
        if running && batch.contains(source.id) && tests.count < mode.rounds.count {
            return ("排队中", .secondary)
        }
        if tests.contains(where: { $0.status == .stopped }) { return ("已停止", .secondary) }
        if tests.isEmpty { return (selected.contains(source.id) ? "待测" : "—", .secondary) }
        if tests.allSatisfy({ $0.status == .failed }) { return ("测试失败", .red) }
        if tests.contains(where: { $0.status == .failed || $0.status == .partial }) { return ("部分异常", .orange) }
        return ("已完成", .green)
    }

    var reading: Double? {
        if let live { return live.bytes > 0 ? live.samples.last?.speed : nil }
        return last?.result.status == .stopped ? nil : last?.result.speed
    }

    var gaugeStatus: String {
        if let live { return live.bytes == 0 ? "连接中" : "实时速度" }
        let modeTitle = last?.round.mode.title ?? ""
        switch last?.result.status {
        case .complete: return modeTitle + "均速"
        case .partial: return modeTitle + "均速 · 部分异常"
        case .failed: return "测试失败"
        case .stopped: return "已停止"
        case nil: return ""
        }
    }

    var gaugeContext: String {
        guard let round = live ?? last?.round else {
            return selected.isEmpty ? "勾选至少一个下载源" : "等待开始"
        }
        let modeName = round.mode == .multi ? "多线程（\(round.connections) 并发）" : round.mode.title
        let detail = live.flatMap { $0.bytes > 0 ? formatBytes($0.bytes) : nil }
            ?? (live == nil ? last.map { formatSeconds($0.result.seconds) } : nil)
        return [round.source.name, modeName, detail].compactMap { $0 }.joined(separator: " · ")
    }
}

private func formatSpeed(_ speed: Double?) -> String {
    guard let speed else { return "—" }
    return speed.formatted(.number.precision(.fractionLength(speed > 0 && speed < 1 ? 2 : 1)))
}

private func formatSeconds(_ seconds: Double) -> String {
    seconds.formatted(.number.precision(.fractionLength(2))) + " 秒"
}

private func formatBytes(_ bytes: Int) -> String {
    let mib = 1_048_576
    if bytes >= mib {
        return (Double(bytes) / Double(mib)).formatted(.number.precision(.fractionLength(0...1))) + " MiB"
    }
    return (Double(bytes) / 1024).formatted(.number.precision(.fractionLength(0...1))) + " KiB"
}

@main
struct RoutebenchApp: App {
    @StateObject private var model = BenchmarkModel()

    var body: some Scene {
        Window("Routebench", id: "main") {
            BenchmarkView(model: model)
                .frame(minWidth: 780, minHeight: 560)
        }
        .defaultSize(width: 990, height: 780)
        .windowResizability(.contentMinSize)
    }
}

private struct BenchmarkView: View {
    @ObservedObject var model: BenchmarkModel
    private let latencyWidth: CGFloat = 96

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("线路测速")
                    .font(.system(size: 30, weight: .semibold))
                    .accessibilityAddTraits(.isHeader)
                HStack(alignment: .top, spacing: 16) {
                    settings.frame(width: 282)
                    Speedometer(model: model)
                }
                sourceTable
            }
            .frame(maxWidth: 1040)
            .padding(.horizontal, 24)
            .padding(.top, 15)
            .padding(.bottom, 24)
            .frame(maxWidth: .infinity)
        }
        .background(Color(nsColor: .windowBackgroundColor))
        .sheet(item: $model.inspected) { source in
            SourceDetails(model: model, source: source)
        }
    }

    private var settings: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("测试设置").font(.headline)
            Picker("测速模式", selection: $model.mode) {
                ForEach(DownloadMode.allCases) { mode in Text(mode.title).tag(mode) }
            }
            .labelsHidden()
            .pickerStyle(.segmented)
            .disabled(model.running)

            VStack(spacing: 8) {
                if model.mode != .single {
                    setting("并发连接数", $model.streams, [2, 4, 8]) { "\($0)" }
                }
                setting("每轮最长时长", $model.seconds, [3, 5, 10]) { "\($0) 秒" }
                setting("每轮下载上限", $model.megabytes, [8, 32, 100]) {
                    $0 == 100 ? "100 MB" : "\($0) MiB"
                }
            }
            .disabled(model.running)

            Spacer(minLength: 0)
            Text(model.selected.isEmpty ? "请勾选要测试的下载源" : "预计最多下载 " + formatBytes(model.budget))
                .font(.caption)
                .foregroundStyle(.secondary)

            if model.running {
                Button(action: model.stop) {
                    Text(model.stopping ? "正在停止…" : "停止测速").frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .disabled(model.stopping)
                .accessibilityIdentifier("stop-benchmark")
            } else {
                Button(action: model.start) {
                    Text("开始测速").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .keyboardShortcut(.defaultAction)
                .disabled(model.selected.isEmpty)
                .accessibilityIdentifier("start-benchmark")
            }

            Text(model.notice)
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("benchmark-notice")
        }
        .padding(17)
        .frame(height: 278, alignment: .topLeading)
        .background(.background, in: RoundedRectangle(cornerRadius: 14))
        .overlay { PanelOutline() }
    }

    private func setting(_ title: String, _ value: Binding<Int>, _ values: [Int],
                         _ label: @escaping (Int) -> String) -> some View {
        HStack {
            Text(title)
            Spacer()
            Picker(title, selection: value) {
                ForEach(values, id: \.self) { option in Text(label(option)).tag(option) }
            }
            .labelsHidden()
            .frame(width: 89, alignment: .trailing)
        }
    }

    private var sourceTable: some View {
        VStack(spacing: 0) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text("下载源").font(.headline).accessibilityAddTraits(.isHeader)
                Text("已选 \(model.selected.count) / \(model.sources.count)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
            }
            .padding(.horizontal, 17)
            .padding(.vertical, 12)

            VStack(spacing: 0) {
                HStack(spacing: 12) {
                    Button(action: model.selectAll) {
                        Image(systemName: model.selected.count == model.sources.count ? "checkmark.square.fill" :
                            model.selected.isEmpty ? "square" : "minus.square.fill")
                            .font(.system(size: 14))
                            .foregroundStyle(model.selected.isEmpty ? Color.secondary : Color.accentColor)
                            .frame(width: 22)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(model.selected.count == model.sources.count ? "取消全选" : "全选下载源")
                    .disabled(model.running)
                    Text("来源").frame(maxWidth: .infinity, alignment: .leading)
                    Text("延迟 · ms")
                        .frame(width: latencyWidth, alignment: .leading)
                        .help("HTTPS 请求到收到响应头的耗时。对比优先显示单线程，多线程采用各连接的中位数。")
                    Text("单线程 · MB/s").frame(width: 130, alignment: .leading)
                    Text("多线程 · MB/s").frame(width: 130, alignment: .leading)
                    Text("状态").frame(width: 85, alignment: .leading)
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 16)
                .frame(height: 30)
                .background(.secondary.opacity(0.08))

                ForEach(model.sources) { source in
                    Divider().opacity(0.5)
                    sourceRow(source)
                }
            }
        }
        .background(.background, in: RoundedRectangle(cornerRadius: 14))
        .clipShape(RoundedRectangle(cornerRadius: 14))
        .overlay { PanelOutline() }
    }

    private func sourceRow(_ source: DownloadSource) -> some View {
        let (status, color) = model.rowStatus(source)
        let active = model.live?.source.id == source.id
        let hasResults = model.results[source.id]?.values.contains { $0.speed != nil } ?? false
        let background = active ? Color.accentColor.opacity(0.07) :
            (hasResults ? Color.accentColor.opacity(0.04) : .clear)
        return HStack(spacing: 12) {
            Toggle("选择\(source.name)", isOn: Binding(
                get: { model.selected.contains(source.id) },
                set: { checked in
                    if checked { model.selected.insert(source.id) }
                    else { model.selected.remove(source.id) }
                }))
            .toggleStyle(.checkbox)
            .labelsHidden()
            .frame(width: 22)
            .disabled(model.running)
            .accessibilityIdentifier("source-" + source.id)

            HStack(spacing: 8) {
                Button { model.inspected = source } label: {
                    HStack(spacing: 4) {
                        Text(source.name).fontWeight(.medium)
                        Image(systemName: "chart.xyaxis.line").font(.caption2).foregroundStyle(.secondary)
                    }
                }
                .buttonStyle(.borderless)
                .help("查看\(source.name)的速度曲线")
                .accessibilityLabel("查看\(source.name)的速度曲线")

                Text(source.region + " · " + source.provider)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            latencyMetric(source, active: active).frame(width: latencyWidth, alignment: .leading)
            metric(source, .single).frame(width: 130, alignment: .leading)
            metric(source, .multi).frame(width: 130, alignment: .leading)
            HStack(spacing: 5) {
                Circle().fill(color).frame(width: 5, height: 5)
                    .opacity(color == .secondary ? 0 : 1)
                    .accessibilityHidden(true)
                Text(status).font(.caption.weight(.medium))
                    .foregroundStyle(color == .secondary ? Color.secondary : Color.primary)
                    .accessibilityIdentifier("status-" + source.id)
            }
            .frame(width: 85, alignment: .leading)
        }
        .padding(.horizontal, 16)
        .frame(height: 41)
        .background(background)
    }

    private func latencyMetric(_ source: DownloadSource, active: Bool) -> some View {
        let results = model.results[source.id]
        let latency = [results?[.single], results?[.multi]].compactMap { result -> Double? in
            guard let result, result.status != .stopped else { return nil }
            return result.responseMilliseconds
        }.first
        let milliseconds = latency?.formatted(.number.precision(.fractionLength(0)))
        let label = milliseconds.map { $0 + " 毫秒" } ?? (active ? "测量中" : "未测得")
        return Text(milliseconds ?? (active ? "测量中" : "—"))
            .monospacedDigit()
            .foregroundStyle(milliseconds != nil ? Color.primary : active ? Color.accentColor : Color.secondary)
            .accessibilityLabel("HTTPS 延迟")
            .accessibilityValue(label)
            .accessibilityIdentifier("latency-" + source.id)
    }

    private func metric(_ source: DownloadSource, _ mode: DownloadMode) -> some View {
        let result = model.results[source.id]?[mode]
        let live = model.live
        return VStack(alignment: .leading, spacing: 1) {
            if let live, live.source.id == source.id && live.mode == mode {
                Text(live.bytes > 0 ? formatSpeed(live.samples.last?.speed) : "连接中")
                    .foregroundStyle(Color.accentColor)
            } else if let result {
                switch result.status {
                case .complete, .partial:
                    Text(formatSpeed(result.speed)).fontWeight(.semibold)
                    Text(formatSeconds(result.seconds)).font(.caption2).foregroundStyle(.secondary)
                case .stopped:
                    Text("已停止").foregroundStyle(.secondary)
                case .failed:
                    Text("失败").foregroundStyle(.red)
                }
            } else {
                Text("—").foregroundStyle(.secondary)
            }
        }
        .monospacedDigit()
        .help(result?.errors.joined(separator: "；") ?? "")
        .accessibilityIdentifier("metric-\(source.id)-\(mode.rawValue)")
    }
}

private struct PanelOutline: View {
    var body: some View {
        RoundedRectangle(cornerRadius: 14).strokeBorder(.secondary.opacity(0.19))
            .allowsHitTesting(false)
    }
}

private struct Speedometer: View {
    @ObservedObject var model: BenchmarkModel
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var tint: Color {
        (model.live?.mode ?? model.last?.round.mode) == .multi ? .teal : .accentColor
    }

    var body: some View {
        VStack(spacing: 5) {
            HStack {
                Text("下载速度").font(.headline)
                Spacer()
            }
            Spacer(minLength: 5)

            VStack(spacing: 4) {
                ZStack(alignment: .bottom) {
                    GaugeArc()
                        .stroke(Color.secondary.opacity(0.17), style: StrokeStyle(lineWidth: 16, lineCap: .round))
                    if let speed = model.reading, speed > 0 {
                        GaugeArc()
                            .trim(from: 0, to: min(1, speed / Double(model.scale)))
                            .stroke(tint.gradient, style: StrokeStyle(lineWidth: 16, lineCap: .round))
                            .animation(reduceMotion ? nil : .easeOut(duration: 0.20), value: speed)
                    }
                    VStack(spacing: 1) {
                        Text(formatSpeed(model.reading))
                            .font(.system(size: 53, weight: .semibold, design: .rounded))
                            .monospacedDigit()
                            .accessibilityIdentifier("gauge-reading")
                        HStack(spacing: 6) {
                            Text("MB/s").foregroundStyle(.secondary)
                            if !model.gaugeStatus.isEmpty {
                                Text("·").foregroundStyle(.secondary).accessibilityHidden(true)
                                Text(model.gaugeStatus)
                                    .foregroundStyle(model.live == nil ? Color.secondary : tint)
                                    .accessibilityIdentifier("gauge-status")
                            }
                        }
                        .font(.subheadline.weight(.medium))
                    }
                    .padding(.bottom, 13)
                }
                .frame(width: 300, height: 159)
                HStack {
                    Text("0")
                    Spacer()
                    Text(model.scale.formatted())
                }
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
                .frame(width: 286)
                .accessibilityHidden(true)
            }

            Text(model.gaugeContext)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("gauge-context")
            Spacer(minLength: 0)
        }
        .padding(17)
        .frame(maxWidth: .infinity)
        .frame(height: 278)
        .background {
            RoundedRectangle(cornerRadius: 14)
                .fill(.background)
                .overlay {
                    RoundedRectangle(cornerRadius: 14)
                        .fill(.radialGradient(colors: [tint.opacity(0.07), .clear],
                            center: .center, startRadius: 10, endRadius: 220))
                }
        }
        .overlay { PanelOutline() }
    }
}

private struct GaugeArc: Shape {
    func path(in rect: CGRect) -> Path {
        let radius = min(rect.width / 2, rect.height) - 8
        let center = CGPoint(x: rect.midX, y: rect.maxY - 8)
        return Path { path in
            path.addArc(center: center, radius: radius,
                startAngle: .degrees(180), endAngle: .degrees(360), clockwise: false)
        }
    }
}

private struct SourceDetails: View {
    @ObservedObject var model: BenchmarkModel
    let source: DownloadSource
    @Environment(\.dismiss) private var dismiss

    private func points(_ mode: DownloadMode) -> [SpeedSample] {
        if let live = model.live, live.source.id == source.id && live.mode == mode {
            return live.samples
        }
        return model.results[source.id]?[mode]?.samples ?? []
    }

    var body: some View {
        let modes: [DownloadMode] = [.single, .multi]
        let errors = Set(model.results[source.id]?.values.flatMap(\.errors) ?? [])
        VStack(alignment: .leading, spacing: 15) {
            HStack {
                Text(source.name + " · 速度曲线").font(.title2.weight(.semibold))
                Spacer()
                Button("关闭") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if modes.allSatisfy({ points($0).isEmpty }) {
                Text("暂无测速样本").foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, minHeight: 182)
            } else {
                Chart {
                    ForEach(modes) { mode in
                        ForEach(points(mode).indices, id: \.self) { index in
                            let sample = points(mode)[index]
                            LineMark(x: .value("时间（秒）", sample.seconds),
                                     y: .value("速度（MB/s）", sample.speed),
                                     series: .value("模式", mode.title))
                                .foregroundStyle(by: .value("模式", mode.title))
                            if points(mode).count == 1 {
                                PointMark(x: .value("时间（秒）", sample.seconds),
                                          y: .value("速度（MB/s）", sample.speed))
                                    .foregroundStyle(by: .value("模式", mode.title))
                            }
                        }
                    }
                }
                .chartForegroundStyleScale(["单线程": Color.accentColor, "多线程": Color.teal])
                .chartXAxisLabel("秒")
                .chartYAxisLabel("MB/s")
                .frame(height: 182)
            }
            if !errors.isEmpty {
                Text(errors.sorted().joined(separator: "；")).font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(22)
        .frame(width: 525)
    }
}
