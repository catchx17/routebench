import Foundation

struct DownloadSource: Identifiable, Sendable {
    let id: String
    let name: String
    let region: String
    let provider: String
    let url: URL
    let fileBytes: Int

    private static let mainlandMirrors = [
        ("tuna", "清华 TUNA", "北京", "mirrors.tuna.tsinghua.edu.cn"),
        ("sjtu", "上海交大", "上海", "mirror.sjtu.edu.cn"),
        ("nju", "南京大学", "南京", "mirrors.nju.edu.cn"),
        ("huawei", "华为云", "中国大陆", "mirrors.huaweicloud.com"),
    ].map { id, name, region, host in
        DownloadSource(id: id, name: name, region: region, provider: "Ubuntu 镜像",
            url: URL(string: "https://\(host)/ubuntu-releases/22.04/ubuntu-22.04.5-live-server-amd64.iso")!,
            fileBytes: 2_136_926_208)
    }

    private static let dataPacket = [
        ("hkg", "香港", "亚太"), ("tyo", "东京", "亚太"), ("sin", "新加坡", "亚太"),
        ("syd", "悉尼", "亚太"), ("fra", "法兰克福", "欧洲"), ("lon", "伦敦", "欧洲"),
        ("lax", "洛杉矶", "北美"),
    ].map { id, name, region in
        DownloadSource(id: id, name: name, region: region, provider: "DataPacket",
            url: URL(string: "https://\(id).download.datapacket.com/100mb.bin")!,
            fileBytes: 100_000_000)
    }

    static let builtIn = mainlandMirrors + dataPacket
}

enum DownloadMode: String, CaseIterable, Identifiable, Sendable {
    case single, multi, compare

    var id: String { rawValue }
    var title: String {
        switch self {
        case .single: "单线程"
        case .multi: "多线程"
        case .compare: "对比"
        }
    }
    var rounds: [DownloadMode] { self == .compare ? [.single, .multi] : [self] }
}

struct SpeedSample: Sendable {
    let seconds: Double
    let speed: Double
}

struct DownloadResult: Sendable {
    enum Status: Sendable { case complete, partial, failed, stopped }

    let status: Status
    let seconds: Double
    let bytes: Int
    let connections: Int
    let successful: Int
    let responseMilliseconds: Double?
    let samples: [SpeedSample]
    let errors: [String]

    var speed: Double? {
        bytes > 0 ? Double(bytes) / seconds / 1_000_000 : nil
    }
}

final class DownloadRound: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private struct Connection {
        let session: URLSession
        let range: Range<Int>
        var bytes = 0
        var complete = false
        var error: String?
        var responseMilliseconds: Double?
    }

    private let source: DownloadSource
    private let connections: Int
    private let limit: Int
    private let duration: Int
    private let onSample: @Sendable (SpeedSample, Int) -> Void
    private let queue = DispatchQueue(label: "Routebench.download")
    private let delegateQueue = OperationQueue()
    private var streams = [ObjectIdentifier: Connection]()
    private var continuation: CheckedContinuation<DownloadResult, Never>?
    private var timer: DispatchSourceTimer?
    private var started = 0.0
    private var transferEndedAt: Double?
    private var sampleTime = 0.0
    private var sampleBytes = 0
    private var received = 0
    private var samples = [SpeedSample]()
    private var cancelled = false

    init(source: DownloadSource, connections: Int, limit: Int, duration: Int,
         onSample: @escaping @Sendable (SpeedSample, Int) -> Void) {
        self.source = source
        self.connections = connections
        self.limit = min(limit, source.fileBytes)
        self.duration = duration
        self.onSample = onSample
        super.init()
        delegateQueue.maxConcurrentOperationCount = 1
        delegateQueue.underlyingQueue = queue
    }

    func run() async -> DownloadResult {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                queue.async { self.start(continuation) }
            }
        } onCancel: {
            queue.async {
                self.cancelled = true
                self.finish()
            }
        }
    }

    private var clock: Double { ProcessInfo.processInfo.systemUptime }

    private func start(_ continuation: CheckedContinuation<DownloadResult, Never>) {
        self.continuation = continuation
        started = clock
        sampleTime = started
        guard !cancelled else {
            finish()
            return
        }

        var offset = 0
        for index in 0..<connections {
            let size = limit / connections + (index < limit % connections ? 1 : 0)
            let range = offset..<(offset + size)
            offset = range.upperBound
            let configuration = URLSessionConfiguration.ephemeral
            configuration.httpMaximumConnectionsPerHost = 1
            configuration.urlCache = nil
            configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
            configuration.timeoutIntervalForRequest = Double(duration) + 1
            configuration.timeoutIntervalForResource = Double(duration) + 1
            // Each range owns a session so concurrent transfers do not share an HTTP/2 session.
            let session = URLSession(configuration: configuration, delegate: self, delegateQueue: delegateQueue)

            var request = URLRequest(url: source.url)
            request.setValue("bytes=\(range.lowerBound)-\(range.upperBound - 1)", forHTTPHeaderField: "Range")
            request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
            streams[ObjectIdentifier(session)] = Connection(session: session, range: range)
            session.dataTask(with: request).resume()
        }

        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(250), repeating: .milliseconds(250), leeway: .milliseconds(20))
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            let now = self.clock
            if now - self.started >= Double(self.duration) {
                self.finish()
            } else {
                self.sample(at: now)
            }
        }
        self.timer = timer
        timer.resume()
        queue.asyncAfter(deadline: .now() + max(0, Double(duration) - (clock - started))) { [weak self] in
            self?.finish()
        }
    }

    private func sample(at time: Double) {
        let elapsed = time - sampleTime
        guard elapsed > 0 else { return }
        let sample = SpeedSample(seconds: time - started,
                                 speed: Double(received - sampleBytes) / elapsed / 1_000_000)
        samples.append(sample)
        sampleTime = time
        sampleBytes = received
        onSample(sample, received)
    }

    private func finish() {
        guard continuation != nil, transferEndedAt == nil else { return }
        let end = min(clock, started + Double(duration))
        transferEndedAt = end
        timer?.cancel()
        timer = nil
        if received > sampleBytes && (samples.isEmpty || end - sampleTime >= 0.05) {
            sample(at: end)
        }
        for stream in streams.values {
            if stream.complete { stream.session.finishTasksAndInvalidate() }
            else { stream.session.invalidateAndCancel() }
        }
        if cancelled || streams.values.allSatisfy(\.complete) {
            deliverResult()
        } else {
            // Let timed-out sessions report transaction metrics after cancellation.
            queue.asyncAfter(deadline: .now() + .milliseconds(250)) { [weak self] in
                self?.deliverResult()
            }
        }
    }

    private func deliverResult() {
        guard let continuation, let end = transferEndedAt else { return }
        self.continuation = nil
        let successful = streams.values.filter { $0.bytes > 0 && $0.error == nil }.count
        var errors = Array(Set(streams.values.compactMap(\.error))).sorted()
        if !cancelled && successful < connections && errors.isEmpty {
            errors.append("有连接在限时内未返回有效数据")
        }
        let status: DownloadResult.Status
        if cancelled { status = .stopped }
        else if received == 0 { status = .failed }
        else if successful < connections { status = .partial }
        else { status = .complete }

        let responses = streams.values.compactMap(\.responseMilliseconds).sorted()
        let responseMilliseconds: Double? = responses.isEmpty ? nil :
            (responses[(responses.count - 1) / 2] + responses[responses.count / 2]) / 2
        streams.removeAll()
        continuation.resume(returning: DownloadResult(status: status, seconds: max(0.001, end - started),
            bytes: received, connections: connections, successful: successful,
            responseMilliseconds: responseMilliseconds, samples: samples, errors: errors))
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void) {
        let id = ObjectIdentifier(session)
        guard transferEndedAt == nil, var stream = streams[id], let response = response as? HTTPURLResponse else {
            completionHandler(.cancel)
            return
        }
        if matchesRange(response, stream.range) {
            completionHandler(.allow)
            return
        }

        stream.error = [200, 206].contains(response.statusCode)
            ? "下载源未返回预期的字节范围" : "HTTP \(response.statusCode)"
        streams[id] = stream
        completionHandler(.cancel)
    }

    private func matchesRange(_ response: HTTPURLResponse, _ range: Range<Int>) -> Bool {
        let expected = "bytes \(range.lowerBound)-\(range.upperBound - 1)/"
        let contentRange = response.value(forHTTPHeaderField: "Content-Range")?.lowercased() ?? ""
        let encoding = response.value(forHTTPHeaderField: "Content-Encoding")?.lowercased() ?? "identity"
        return response.statusCode == 206 && contentRange.hasPrefix(expected) && encoding == "identity"
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        let id = ObjectIdentifier(session)
        guard transferEndedAt == nil, var stream = streams[id], stream.error == nil else { return }
        guard clock - started < Double(duration) else {
            finish()
            return
        }
        let count = min(data.count, stream.range.count - stream.bytes)
        stream.bytes += count
        received += count
        streams[id] = stream
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didFinishCollecting metrics: URLSessionTaskMetrics) {
        let id = ObjectIdentifier(session)
        guard var stream = streams[id], let last = metrics.transactionMetrics.last,
              let response = last.response as? HTTPURLResponse, matchesRange(response, stream.range),
              let requestStart = metrics.transactionMetrics.first?.fetchStartDate,
              let responseStart = last.responseStartDate else { return }

        let milliseconds = responseStart.timeIntervalSince(requestStart) * 1000
        guard milliseconds >= 0 else { return }
        stream.responseMilliseconds = milliseconds
        streams[id] = stream
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        let id = ObjectIdentifier(session)
        guard var stream = streams[id] else { return }
        if transferEndedAt == nil && stream.error == nil {
            if let error { stream.error = error.localizedDescription }
            else if stream.bytes != stream.range.count { stream.error = "下载数据提前结束" }
        }
        stream.complete = true
        streams[id] = stream
        if streams.values.allSatisfy(\.complete) {
            if transferEndedAt == nil { finish() }
            else { deliverResult() }
        }
    }
}
