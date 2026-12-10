// A minimal SwiftUI app used to show building and running macOS apps from Windows or Linux
// with Orchard, using only the Xcode Command Line Tools (see build.sh).
import SwiftUI

@main
struct HelloOrchardApp: App {
    var body: some Scene {
        WindowGroup("Hello Orchard") {
            ContentView()
        }
        .defaultSize(width: 420, height: 300)
    }
}

struct ContentView: View {
    @State private var taps = 0
    @State private var name = ""

    var body: some View {
        VStack(spacing: 16) {
            Image(systemName: "applelogo")
                .font(.system(size: 44))
            Text("Hello from macOS, built on the host!")
                .font(.title2.weight(.semibold))
            TextField("Your name", text: $name)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 240)
            Button(name.isEmpty ? "Tapped \(taps) times" : "Hi \(name)! (\(taps))") {
                taps += 1
            }
            .buttonStyle(.borderedProminent)
            Text(ProcessInfo.processInfo.operatingSystemVersionString)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(32)
        .frame(minWidth: 380, minHeight: 260)
    }
}
