// 系统翻译小助手（macOS）：小说阅读器启动它，用苹果自带的翻译（离线、免费）翻译段落。
//
// 协议：标准输入每行一个任务 {"id":1,"to":"zh-Hans","texts":["..."]}，
//       标准输出每行一个结果 {"id":1,"texts":["..."]} 或 {"id":1,"error":"notInstalled","detail":"..."}。
// error 取值：notInstalled（语言包没下载）、unsupported（系统太旧或不支持这对语言）、
//            unknownLanguage（认不出原文语言）、其他。
// 原文语言由 NaturalLanguage 识别；原文已经是目标语言时原样返回。
// notInstalled 时带上 "pair":"zh-Hant:en"，下载时用。
//
// 下载语言包：nr-translate --download [源:目标 ...]
//   开一个小窗口，逐个让系统弹出“下载语言包”的对话框（苹果自己的），默认英语↔简体中文，
//   参数里可以再加别的语言对。全部装好输出 {"ok":true} 并退出 0，否则输出 {"ok":false} 退出 1。
//
// 编译：./scripts/build-translate-helper.sh
import Foundation
import NaturalLanguage
#if canImport(Translation)
import Translation
#endif
#if canImport(SwiftUI)
import SwiftUI
#endif

struct Job: Decodable {
    let id: Int
    let to: String
    let texts: [String]
}

struct Reply: Encodable {
    let id: Int
    var texts: [String]? = nil
    var error: String? = nil
    var detail: String? = nil
    var pair: String? = nil
}

func send(_ r: Reply) {
    if let d = try? JSONEncoder().encode(r), let s = String(data: d, encoding: .utf8) {
        print(s)
        fflush(stdout)
    }
}

/// 识别原文语言；中文分简繁（翻译包也分）。
func detect(_ texts: [String]) -> String? {
    let r = NLLanguageRecognizer()
    r.processString(texts.joined(separator: "\n"))
    return r.dominantLanguage?.rawValue
}

func base(_ code: String) -> String {
    code.hasPrefix("zh") ? code : String(code.prefix(2))
}

#if compiler(>=6.2) && canImport(Translation)
@available(macOS 26.0, *)
final class Translator {
    var sessions: [String: TranslationSession] = [:]

    func run(_ job: Job) async -> Reply {
        guard let src = detect(job.texts) else { return Reply(id: job.id, error: "unknownLanguage") }
        if base(src) == base(job.to) || (src.hasPrefix("zh") && job.to.hasPrefix("zh")) {
            return Reply(id: job.id, texts: job.texts)
        }
        let key = "\(src)>\(job.to)"
        let session = sessions[key] ?? TranslationSession(installedSource: Locale.Language(identifier: src), target: Locale.Language(identifier: job.to))
        sessions[key] = session
        do {
            let reqs = job.texts.enumerated().map { TranslationSession.Request(sourceText: $1, clientIdentifier: String($0)) }
            var out = job.texts
            for r in try await session.translations(from: reqs) {
                if let i = r.clientIdentifier.flatMap(Int.init), i < out.count { out[i] = r.targetText }
            }
            return Reply(id: job.id, texts: out)
        } catch {
            sessions[key] = nil
            let code: String
            switch error {
            case TranslationError.notInstalled: code = "notInstalled"
            case TranslationError.unsupportedSourceLanguage, TranslationError.unsupportedTargetLanguage,
                 TranslationError.unsupportedLanguagePairing: code = "unsupported"
            case TranslationError.unableToIdentifyLanguage: code = "unknownLanguage"
            default: code = "other"
            }
            return Reply(id: job.id, error: code, detail: "\(src) → \(job.to)：\(error.localizedDescription)", pair: "\(src):\(job.to)")
        }
    }
}

// ---------------------------------------------------------------------------
// 下载语言包

@available(macOS 26.0, *)
struct DownloadView: View {
    let pairs: [(String, String)]
    @State private var idx = -1
    @State private var lines: [String] = []
    @State private var allOk = true
    @State private var finished = false
    @State private var config: TranslationSession.Configuration?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("下载翻译语言包").font(.title2).bold()
            Text("双语对照用苹果自带的翻译，第一次要下载语言包。只要下载一次，之后不联网也能翻译。\n系统弹出对话框时，请点“下载”。")
                .fixedSize(horizontal: false, vertical: true)
            ForEach(Array(lines.enumerated()), id: \.offset) { Text($0.element) }
            HStack {
                Spacer()
                if finished {
                    Button("完成") { finish() }.keyboardShortcut(.defaultAction)
                } else {
                    ProgressView().controlSize(.small)
                }
            }
        }
        .padding(20)
        .frame(width: 460)
        .task { await next() }
        .translationTask(config) { session in
            let (s, t) = pairs[idx]
            do {
                try await session.prepareTranslation()
                // 用户点了“取消”时也不报错，所以再查一遍
                let ok = await LanguageAvailability().status(from: lang(s), to: lang(t)) == .installed
                record(ok ? "✅ \(name(s)) → \(name(t))：已装好" : "⚠️ \(name(s)) → \(name(t))：没有下载", ok)
            } catch {
                record("⚠️ \(name(s)) → \(name(t))：\(error.localizedDescription)", false)
            }
            await next()
        }
    }

    func lang(_ code: String) -> Locale.Language { Locale.Language(identifier: code) }

    func name(_ code: String) -> String {
        Locale(identifier: "zh-Hans").localizedString(forIdentifier: code) ?? code
    }

    func record(_ line: String, _ ok: Bool) {
        lines.append(line)
        if !ok { allOk = false }
    }

    /// 下一个语言对：已装好的跳过，系统不支持的记下来跳过。
    func next() async {
        while idx + 1 < pairs.count {
            idx += 1
            let (s, t) = pairs[idx]
            switch await LanguageAvailability().status(from: lang(s), to: lang(t)) {
            case .installed:
                record("✅ \(name(s)) → \(name(t))：已经装好了", true)
            case .supported:
                lines.append("⏳ \(name(s)) → \(name(t))：等你点“下载”…")
                config = TranslationSession.Configuration(source: lang(s), target: lang(t))
                return
            default:
                record("⚠️ \(name(s)) → \(name(t))：系统不支持", false)
            }
        }
        lines.removeAll { $0.hasPrefix("⏳") }
        finished = true
        if allOk {
            try? await Task.sleep(for: .seconds(1.2))
            finish()
        }
    }

    func finish() {
        print(allOk ? #"{"ok":true}"# : #"{"ok":false}"#)
        fflush(stdout)
        exit(allOk ? 0 : 1)
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@available(macOS 26.0, *)
func runDownloader(_ args: [String]) -> Never {
    var pairs = [("en", "zh-Hans"), ("zh-Hans", "en")]
    for a in args {
        let p = a.split(separator: ":").map(String.init)
        if p.count == 2, !pairs.contains(where: { $0 == (p[0], p[1]) }) { pairs.append((p[0], p[1])) }
    }
    let app = NSApplication.shared
    let delegate = AppDelegate()
    app.delegate = delegate
    app.setActivationPolicy(.regular)
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 460, height: 220), styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.title = "小说阅读器"
    window.contentView = NSHostingView(rootView: DownloadView(pairs: pairs))
    window.center()
    window.makeKeyAndOrderFront(nil)
    app.activate(ignoringOtherApps: true)
    app.run()
    exit(1)
}
#endif

func main() async {
    #if compiler(>=6.2) && canImport(Translation)
    guard #available(macOS 26.0, *) else {
        while let line = readLine() {
            let id = (try? JSONDecoder().decode(Job.self, from: Data(line.utf8)))?.id ?? 0
            send(Reply(id: id, error: "unsupported", detail: "系统翻译需要 macOS 26 或更新版本"))
        }
        return
    }
    let t = Translator()
    while let line = readLine() {
        guard let job = try? JSONDecoder().decode(Job.self, from: Data(line.utf8)) else { continue }
        send(await t.run(job))
    }
    #else
    FileHandle.standardError.write(Data("NO_SYSTEM_TRANSLATION_BUILD\n".utf8))
    while let line = readLine() {
        let id = (try? JSONDecoder().decode(Job.self, from: Data(line.utf8)))?.id ?? 0
        send(Reply(id: id, error: "unsupported", detail: "这个版本没有编进系统翻译"))
    }
    #endif
}

if CommandLine.arguments.count > 1 && CommandLine.arguments[1] == "--download" {
    #if compiler(>=6.2) && canImport(Translation)
    if #available(macOS 26.0, *) {
        runDownloader(Array(CommandLine.arguments.dropFirst(2)))
    }
    #endif
    print(#"{"ok":false,"error":"unsupported"}"#)
    exit(2)
}
await main()
