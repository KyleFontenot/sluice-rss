import SwiftUI

/// First-run screen: enter the Sluice address and check that it answers.
/// Plain grouped settings list, in the spirit of the app's design direction.
struct ServerSetupView: View {
    @AppStorage("serverAddress") private var address = ""
    @State private var state: CheckState = .idle

    enum CheckState {
        case idle, checking
        case ok(version: String)
        case failed(String)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("sluice.example.com", text: $address)
                        .textContentType(.URL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .onSubmit(check)
                } header: {
                    Text("Server")
                } footer: {
                    Text("The address of your Sluice server.")
                }

                Section {
                    Button(action: check) {
                        HStack {
                            Text("Check Connection")
                            Spacer()
                            if case .checking = state { ProgressView() }
                        }
                    }
                    .disabled(address.isEmpty || isChecking)

                    switch state {
                    case .ok(let version):
                        Label("Connected to Sluice \(version)", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    case .failed(let message):
                        Label(message, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                    case .idle, .checking:
                        EmptyView()
                    }
                }
            }
            .navigationTitle("Tailrace")
        }
    }

    private var isChecking: Bool {
        if case .checking = state { true } else { false }
    }

    private func check() {
        let address = address
        state = .checking
        Task {
            do {
                let health = try await SluiceClient(address: address).health()
                state = health.status == "ok" ? .ok(version: health.version) : .failed("Server reports: \(health.status)")
            } catch {
                state = .failed(error.localizedDescription)
            }
        }
    }
}

#Preview {
    ServerSetupView()
}
