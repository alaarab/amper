import AuthenticationServices
import SwiftUI

/// The password manager's own app: it asks iOS to turn its AutoFill extension on.
@main
struct VaultApp: App {
    @State private var state = "off"

    var body: some Scene {
        WindowGroup {
            VStack(spacing: 24) {
                Text(state).accessibilityIdentifier("state")
                Button("Turn on AutoFill") {
                    ASSettingsHelper.requestToTurnOnCredentialProviderExtension { on in
                        state = on ? "on" : "refused"
                    }
                }
                Button("Check") {
                    ASCredentialIdentityStore.shared.getState { store in
                        state = store.isEnabled ? "on" : "off"
                    }
                }
            }
        }
    }
}
