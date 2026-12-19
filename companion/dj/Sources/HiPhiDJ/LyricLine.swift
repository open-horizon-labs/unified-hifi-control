import Foundation

public struct LyricLine: Sendable, Equatable {
    public let time: TimeInterval
    public let text: String

    public static func parse(_ source: String) -> [Self] {
        var offset = 0.0
        var lines: [Self] = []
        for row in source.split(whereSeparator: \.isNewline) {
            var text = row[...]
            var times: [Double] = []
            while text.first == "[", let end = text.firstIndex(of: "]") {
                let tag = text[text.index(after: text.startIndex)..<end].split(separator: ":")
                guard tag.count == 2, let number = Double(tag[1]), number.isFinite else { break }
                if tag[0] == "offset" { offset = number / 1000 }
                else if let minutes = Int(tag[0]), minutes >= 0, (0..<60).contains(number) {
                    times.append(Double(minutes) * 60 + number)
                } else { break }
                text = text[text.index(after: end)...]
            }
            let lyric = text.trimmingCharacters(in: .whitespaces)
            for time in times { lines.append(Self(time: time, text: lyric)) }
        }
        return lines.sorted { $0.time < $1.time }.map { Self(time: $0.time - offset, text: $0.text) }
    }
}
