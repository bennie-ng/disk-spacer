import Foundation

/// Decimal units (GB = 10^9), as Finder and the CLI show them.
func human(_ bytes: Int64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"]
    var value = Double(abs(bytes)), unit = 0
    while value >= 1000, unit < units.count - 1 { value /= 1000; unit += 1 }
    return unit == 0 ? "\(abs(bytes)) B" : String(format: "%.1f %@", value, units[unit])
}

func humanSigned(_ bytes: Int64) -> String { (bytes < 0 ? "−" : "+") + human(bytes) }

func percent(_ part: Int64, of whole: Int64) -> String {
    let share = Double(part) / Double(max(1, whole)) * 100
    return part > 0 && share < 1 ? "<1%" : "\(Int(share.rounded()))%"
}

func age(of date: Date) -> String {
    if Date().timeIntervalSince(date) < 60 { return "just now" }
    let formatter = RelativeDateTimeFormatter()
    formatter.unitsStyle = .full
    return formatter.localizedString(for: date, relativeTo: Date())
}

func duration(_ seconds: TimeInterval) -> String {
    let s = Int(seconds)
    return s < 60 ? "\(s) s" : "\(s / 60) min \(s % 60) s"
}
