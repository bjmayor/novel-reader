// 系统翻译小助手（macOS）：小说阅读器启动它，用苹果自带的翻译（离线、免费）翻译段落。
//
// 协议：标准输入每行一个任务 {"id":1,"to":"zh-Hans","texts":["..."]}，
//       标准输出每行一个结果 {"id":1,"texts":["..."]} 或 {"id":1,"error":"notInstalled","detail":"..."}。
// error 取值：notInstalled（语言包没下载）、unsupported（系统太旧或不支持这对语言）、
//            unknownLanguage（认不出原文语言）、其他。
// 原文语言由 NaturalLanguage 识别；原文已经是目标语言时原样返回。
//
// 编译：./scripts/build-translate-helper.sh
import Foundation
import NaturalLanguage
#if canImport(Translation)
import Translation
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
            return Reply(id: job.id, error: code, detail: "\(src) → \(job.to)：\(error.localizedDescription)")
        }
    }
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

await main()
