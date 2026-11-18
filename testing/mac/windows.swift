// windows PID — the on-screen windows of process PID, one per line: "id x y width height title"
// (points, top-left origin). windows park — moves the pointer to the middle of the main display's
// bottom edge, off the test windows (which open at the top) and away from the hot corners, so no hover
// changes what they show. For testing/mac/parity.sh.
import CoreGraphics
import Foundation

if CommandLine.arguments.count == 2, CommandLine.arguments[1] == "park" {
    let screen = CGDisplayBounds(CGMainDisplayID())
    CGWarpMouseCursorPosition(CGPoint(x: screen.midX, y: screen.maxY - 4))
    exit(0)
}
guard CommandLine.arguments.count == 2, let pid = Int32(CommandLine.arguments[1]) else {
    FileHandle.standardError.write("usage: windows PID | windows park\n".data(using: .utf8)!)
    exit(2)
}
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid && (w[kCGWindowLayer as String] as? Int) == 0 {
    let b = w[kCGWindowBounds as String] as? [String: Double] ?? [:]
    let (width, height) = (Int(b["Width"] ?? 0), Int(b["Height"] ?? 0))
    if width == 0 || height == 0 { continue }
    let title = w[kCGWindowName as String] as? String ?? "-"
    print(w[kCGWindowNumber as String] ?? 0, Int(b["X"] ?? 0), Int(b["Y"] ?? 0), width, height, title)
}
