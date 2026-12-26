import AuthenticationServices
import UIKit

/// The sheet a password manager shows over the app. The login goes back a moment after the tap.
final class ProviderViewController: ASCredentialProviderViewController {
    private let logins = [
        ("first@example.test", "correct-horse-1"),
        ("second.player@example.test", "battery-staple-22"),
    ]

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        let buttons = logins.enumerated().map { index, login in
            UIButton(
                configuration: .filled(),
                primaryAction: UIAction(title: "Login \(index + 1)") { [weak self] _ in
                    let credential = ASPasswordCredential(user: login.0, password: login.1)
                    self?.extensionContext.completeRequest(withSelectedCredential: credential)
                })
        }
        let stack = UIStackView(arrangedSubviews: buttons)
        stack.axis = .vertical
        stack.spacing = 24
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: view.centerYAnchor),
        ])
    }

    override func prepareCredentialList(for _: [ASCredentialServiceIdentifier]) {}
}
