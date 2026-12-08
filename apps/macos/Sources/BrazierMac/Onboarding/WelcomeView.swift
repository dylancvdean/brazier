import SwiftUI

struct WelcomeView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage("finishedWelcome") private var finished = false
    let openConnections: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Image(systemName: "flame.fill")
                .font(.system(size: 48, weight: .light))
                .foregroundStyle(Color.accentColor)
            VStack(alignment: .leading, spacing: 6) {
                Text("Welcome to Brazier Native").font(.largeTitle.bold())
                Text("A native workspace for your local and remote models.")
                    .font(.title3).foregroundStyle(.secondary)
            }
            Divider()
            Label("Use the models and conversations already on this Mac.", systemImage: "desktopcomputer")
            Label("Connect to a Brazier host with an invite or an API key.", systemImage: "link")
            Label("Use incognito for conversations you don’t want to keep.", systemImage: "eye.slash")
            Divider()
            HStack {
                Button("Connect to a Host…") { finished = true; openConnections() }
                Spacer()
                Button("Continue") { finished = true; dismiss() }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(30)
        .frame(width: 490)
    }
}
