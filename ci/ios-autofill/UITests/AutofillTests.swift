import XCTest

/// Fills the sign_in sample from the stand-in password manager, starting on either field, and
/// again after switching. The sample writes what its form holds to a file.
final class AutofillTests: XCTestCase {
    private let environment = ProcessInfo.processInfo.environment
    private let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    private let game = XCUIApplication(bundleIdentifier: "dev.amper.sign-in")
    private var out: String { environment["AUTOFILL_OUT"]! }
    private var state: String { out + "/state.txt" }
    private let filled = [
        "username \"first@example.test\", password 15 characters",
        "username \"second.player@example.test\", password 17 characters",
    ]

    override func setUp() {
        continueAfterFailure = true
    }

    func testTurnOn() {
        let vault = XCUIApplication(bundleIdentifier: "dev.amper.vault")
        vault.launch()
        vault.buttons["Turn on AutoFill"].tap()
        sleep(3)
        picture("turn-on")
        tree("turn-on", [vault, springboard])
        for owner in [springboard, vault] {
            for title in ["Turn On", "Turn On AutoFill", "Allow", "Continue", "OK"] {
                let button = owner.buttons[title]
                if button.exists { button.tap(); break }
            }
        }
        sleep(2)
        vault.buttons["Check"].tap()
        sleep(1)
        picture("turned-on")
        note("AutoFill extension: \(vault.staticTexts["state"].label)")
        XCTAssertEqual(vault.staticTexts["state"].label, "on")
    }

    func testFillFromTheUsername() { fillTwice(password: false) }
    func testFillFromThePassword() { fillTwice(password: true) }

    private func fillTwice(password: Bool) {
        let name = password ? "password-first" : "username-first"
        try? FileManager.default.removeItem(atPath: state)
        game.launchEnvironment["AMPER_SIGN_IN_STATE"] = state
        game.launch()
        XCTAssertTrue(game.secureTextFields.firstMatch.waitForExistence(timeout: 30))
        sleep(2)
        select(password: password)
        for round in 0..<3 {
            let edited = password != (round % 2 == 1)
            if round > 0 { select(password: edited) }
            let label = "\(name)-\(round)-on-\(edited ? "password" : "username")"
            fill(login: round % 2, label: label)
            let got = holds(filled[round % 2])
            note("\(label): \(got)")
            picture(label + "-filled")
            XCTAssertEqual(got, filled[round % 2], label)
        }
        game.terminate()
    }

    /// Touches the game where it draws the field, as a player does.
    private func select(password: Bool) {
        let field = password ? game.secureTextFields.firstMatch : game.textFields.firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.8, dy: 0.5)).tap()
        sleep(2)
    }

    private func fill(login: Int, label: String) {
        let match = NSPredicate(format: "label CONTAINS[c] 'password' OR label CONTAINS[c] 'vault'")
        let keys = [game.keyboards.buttons, game.buttons, game.otherElements, springboard.buttons]
            .map { $0.matching(match) }
        picture(label + "-keyboard")
        guard let key = keys.lazy.flatMap(\.allElementsBoundByIndex).first(where: \.isHittable) else {
            tree(label, [game])
            return XCTFail("\(label): no AutoFill key")
        }
        note("\(label): key \(key.label)")
        key.tap()
        let title = "Login \(login + 1)"
        let provider = XCUIApplication(bundleIdentifier: "dev.amper.vault.provider")
        for _ in 0..<20 {
            for owner in [game, springboard, provider] where owner.buttons[title].exists {
                picture(label + "-sheet")
                owner.buttons[title].tap()
                return
            }
            // iOS may ask first which password manager to use.
            let choice = game.buttons.matching(NSPredicate(format: "label CONTAINS[c] 'vault'")).firstMatch
            if choice.exists, choice.isHittable { choice.tap() }
            sleep(1)
        }
        picture(label + "-no-sheet")
        tree(label, [game, springboard])
        XCTFail("\(label): no password manager sheet")
    }

    private func holds(_ wanted: String) -> String {
        var got = ""
        for _ in 0..<16 {
            got = (try? String(contentsOfFile: state, encoding: .utf8)) ?? "nothing"
            if got == wanted { break }
            usleep(500_000)
        }
        // A second later nothing may have moved.
        sleep(1)
        return (try? String(contentsOfFile: state, encoding: .utf8)) ?? got
    }

    private func note(_ text: String) {
        print("autofill: \(text)")
        let line = Data((text + "\n").utf8)
        let path = out + "/result.txt"
        if let file = FileHandle(forWritingAtPath: path) {
            file.seekToEndOfFile()
            file.write(line)
        } else {
            FileManager.default.createFile(atPath: path, contents: line)
        }
    }

    private func picture(_ name: String) {
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: "\(out)/\(name).png"))
    }

    private func tree(_ name: String, _ apps: [XCUIApplication]) {
        let text = apps.map(\.debugDescription).joined(separator: "\n")
        try? text.write(toFile: "\(out)/\(name)-tree.txt", atomically: true, encoding: .utf8)
    }
}
