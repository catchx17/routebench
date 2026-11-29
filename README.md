# Routebench 线路测速

## 桌面应用

Routebench 的 macOS 和 Windows 桌面版使用同一套 Rust 源码，界面由 egui 和 eframe 绘制。应用内置四个国内镜像和七个 DataPacket 节点。勾选下载源，选择单线程、多线程或对比模式，然后点击「开始测速」。对比模式对每个源依次运行两轮，多线程各连接读取不同的文件区段。表盘显示实时速度，测完显示最后一轮的平均速度。结果表并排显示速度和耗时，点「曲线」查看下载源的速度走势。

测速时会同时记录 HTTPS 请求到收到响应头的耗时，结果显示在「延迟」列，单位为毫秒。多线程取各连接响应耗时的中位数，对比模式优先显示单线程测得的延迟。

国内测点使用同一版本的 Ubuntu Server 镜像。每轮读取所选时长和流量上限允许的区段，收到的字节随即丢弃。[清华 TUNA](https://mirrors.tuna.tsinghua.edu.cn/ubuntu-releases/22.04/) · [上海交大](https://mirror.sjtu.edu.cn/ubuntu-releases/22.04/) · [南京大学](https://mirrors.nju.edu.cn/ubuntu-releases/22.04/) · [华为云](https://mirrors.huaweicloud.com/ubuntu-releases/22.04/)

长测可在「每轮下载上限」选择 512 MiB 或 1 GB，并将「每轮最长时长」设为 30 秒或 60 秒。用这两个流量档位时，DataPacket 节点会自动使用同一测点的 1 GB 文件。[DataPacket 测速文件](https://www.datapacket.com/speed-test-files/asia-pacific)

**macOS** 需要 macOS 14 或更新版本。在 Finder 中前往 `~/Applications`，双击 Routebench。使用稳定版 Rust 在项目目录运行 `./macos/build.sh` 可以重新构建并安装。

**Windows** 双击 `Routebench.exe` 即可使用。在 Windows 上用稳定版 Rust 和 MSVC C++ 构建工具执行 `cargo build --release --locked`，生成 `target\release\routebench.exe`。

## 本地网页版本

在本机比较不同地区下载源的 HTTP 吞吐量。内置香港、东京、新加坡、悉尼、法兰克福、伦敦和洛杉矶的 DataPacket 公开测速文件，也可以添加自己的 HTTP(S) 文件直链。

## 启动

需要 macOS 或 Linux、Python 3.9 及以上、curl。项目使用 Python 标准库和浏览器原生 API，无需安装 Python 或 Node.js 依赖。

macOS 下可双击「启动线路测速.command」，或在项目目录运行以下命令。

```sh
python3 app.py
```

服务默认使用 `http://127.0.0.1:8765`，启动时会打开浏览器。按 Ctrl+C 退出。可以用 `--port 0` 自动选择可用端口，用 `--no-open` 只启动服务。

## 使用

勾选测点并选择单连接、多连接或对比模式。对比模式按测点先跑一次单连接，再跑一次 2、4 或 8 连接，随后再测下一个测点。正在运行的测试可以停止，已经完成的结果可以导出 CSV。点击测点名查看它的速度曲线。自定义来源与设置保存在当前浏览器，当前批次结果保留在运行中的本机进程里。

「延迟检测」由浏览器向每个内置节点发出三次 HTTPS HEAD 请求，显示成功请求的中位数、最小值到最大值及响应次数。「IP 出口」通过浏览器访问 ipify 的 IPv4 和 IPv6 服务，显示各自检测到的公网地址。检测结果保留在当前页面中。这些工具打开页面即可使用。

每轮有独立的时长和文件数据上限。下载内容读入后直接丢弃。每条连接分到等额的数据上限，并各自发出 HTTP/1.1 请求。同一轮的下载速率按收到的有效字节总数除以共同的实际用时计算，包含连接建立时间。HTTP 响应时间是请求到收到响应头所需的时间，多连接取收到数据的连接的中位数。表格优先显示单连接的响应时间。

测得的是本机当前网络出口到特定下载源的吞吐。服务端限速、文件大小、缓存、代理、测试流量上限和当时的网络拥塞都会影响结果。在流量上限内过早完成的测试反映短时下载。自建测点可用足够大的静态文件提供数据。

公开来源见 [DataPacket 亚太测点](https://www.datapacket.com/speed-test-files/asia-pacific)、[欧洲测点](https://www.datapacket.com/speed-test-files/europe) 和 [北美测点](https://www.datapacket.com/speed-test-files/north-america)。
