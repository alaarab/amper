import XCTest

/// Fills the sign_in sample from the stand-in password manager, starting on either field, and
/// again after switching. The sample writes what its form holds to a file.
final class AutofillTests: XCTestCase {
    private let environment = ProcessInfo.processInfo.environment
    private let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    private let game = XCUIApplication(bundleIdentifier: "dev.amper.sign-in")
    private var out: String { environment["AUTOFILL_OUT"]! }
    private var state: String { out + "/state.txt" }
    private var fields: String { out + "/fields.txt" }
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
        sleep(5)
        let answer = vault.staticTexts["state"].label
        vault.buttons["Check"].tap()
        sleep(2)
        picture("turned-on")
        note("AutoFill extension: iOS answered \(answer), its store says \(vault.staticTexts["state"].label)")
        note("Settings: \(turnOnInSettings())")
    }

    /// Settings, General, AutoFill & Passwords: the switch beside the password manager.
    private func turnOnInSettings() -> String {
        let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")
        settings.launch()
        for row in ["General", "AutoFill & Passwords"] {
            let title = settings.staticTexts[row].firstMatch
            for _ in 0..<6 where !(title.exists && title.isHittable) { settings.swipeUp() }
            guard title.exists, title.isHittable else {
                picture("settings")
                tree("settings", [settings])
                return "no row \(row)"
            }
            title.tap()
            sleep(2)
        }
        let vault = settings.switches.matching(NSPredicate(format: "label CONTAINS 'Vault'")).firstMatch
        let before = vault.exists ? "\(vault.value ?? "?")" : "missing"
        if before == "0" {
            vault.coordinate(withNormalizedOffset: CGVector(dx: 0.93, dy: 0.5)).tap()
            sleep(3)
        }
        picture("settings")
        tree("settings", [settings, springboard])
        return "switch was \(before), is \(vault.exists ? "\(vault.value ?? "?")" : "missing")"
    }

    func testFillFromTheUsername() { fillTwice(password: false) }
    func testFillFromThePassword() { fillTwice(password: true) }

    /// On a form for a new account iOS offers no saved logins for the username and a strong
    /// password for the password, as in a plain form, and typing reaches the field it is meant
    /// for. Filling the strong password needs an account the simulator does not have.
    func testFillNewAccount() {
        game.launchEnvironment["AMPER_SIGN_IN_NEW"] = "1"
        start("new-account")
        select(password: false)
        picture("new-account-username")
        tree("new-account-username", [game])
        XCTAssertTrue(game.keyboards.firstMatch.exists)
        let logins = game.buttons.matching(NSPredicate(format: "label CONTAINS[c] 'password'"))
        note("new-account: saved logins offered for the username: \(logins.count > 0)")
        XCTAssertEqual(logins.count, 0)
        game.typeText("new.player")

        select(password: true)
        let strong = game.buttons["Fill Strong Password"]
        let offered = strong.waitForExistence(timeout: 10)
        picture("new-account-password")
        tree("new-account-password", [game])
        note("new-account: strong password offered: \(offered)")
        XCTAssertTrue(offered)
        if offered { game.buttons["Close"].firstMatch.tap() }
        sleep(2)
        game.typeText("my-own-choice")
        let wanted = "username \"new.player\", password 13 characters"
        let got = holds(wanted)
        note("new-account: \(got)")
        picture("new-account-typed")
        XCTAssertEqual(got, wanted)
        game.terminate()
    }

    /// The keyboard closes when a button takes the focus, and a form in the middle of the screen
    /// moves. The first tap still presses the button, a quick one and a slow one.
    func testTapBesideKeyboard() {
        game.launchEnvironment["AMPER_SIGN_IN_CENTRED"] = "1"
        start("tap")
        for (round, held) in [0.0, 0.5].enumerated() {
            select(password: true)
            XCTAssertTrue(game.keyboards.firstMatch.exists)
            picture("tap-\(round)-keyboard")
            let place = ((try? String(contentsOfFile: fields, encoding: .utf8)) ?? "")
                .split(separator: " ").compactMap { Double($0) }
            guard place.count == 6 else { return XCTFail("no button: \(place)") }
            let button = game.coordinate(withNormalizedOffset: CGVector(dx: place[4], dy: place[5]))
            if held > 0 { button.press(forDuration: held) } else { button.tap() }
            let wanted = "username \"\", password 0 characters, pressed \(round + 1)"
            let got = holds(wanted)
            let open = game.keyboards.firstMatch.exists
            note("tap held \(held) s: \(got), keyboard \(open ? "open" : "closed")")
            picture("tap-\(round)-after")
            XCTAssertEqual(got, wanted)
        }
        game.terminate()
    }

    private func fillTwice(password: Bool) {
        let name = password ? "password-first" : "username-first"
        start(name)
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

    private func start(_ name: String) {
        for path in [state, fields] { try? FileManager.default.removeItem(atPath: path) }
        game.launchEnvironment["AMPER_SIGN_IN_STATE"] = state
        game.launchEnvironment["AMPER_SIGN_IN_FIELDS"] = fields
        game.launchEnvironment["AMPER_SIGN_IN_USER"] = ""
        XCUIDevice.shared.orientation = .portrait
        game.launch()
        sleep(4)
        picture(name + "-start")
        tree(name + "-start", [game])
    }

    /// The camera's room is at the top of an upright iPhone and beside a sideways one, however
    /// the game was started.
    func testMargins() {
        let path = out + "/area.txt"
        game.launchEnvironment["AMPER_SIGN_IN_AREA"] = path
        for start in [UIDeviceOrientation.portrait, .landscapeLeft] {
            try? FileManager.default.removeItem(atPath: path)
            XCUIDevice.shared.orientation = start
            sleep(2)
            game.launch()
            for held in [start, .landscapeRight, .portrait, .landscapeLeft] {
                XCUIDevice.shared.orientation = held
                sleep(4)
                let sideways = held != .portrait
                let got = (try? String(contentsOfFile: path, encoding: .utf8)) ?? "nothing"
                let label = "started \(start.isPortrait ? "upright" : "sideways"), held \(held.rawValue)"
                note("\(label): \(got)")
                let part = got.split(separator: " ")
                let edges = part.dropFirst().compactMap { Double($0) }
                guard edges.count == 4 else { XCTFail(label); continue }
                XCTAssertEqual(String(part[0]), sideways ? "sideways" : "upright", label)
                XCTAssertEqual(edges[0] >= 44, !sideways, label)
                XCTAssertEqual(edges[1] >= 44 && edges[3] >= 44, sideways, label)
            }
            game.terminate()
        }
        XCUIDevice.shared.orientation = .portrait
    }

    /// Touches the game where it draws the field, as a player does.
    private func select(password: Bool) {
        let text = (try? String(contentsOfFile: fields, encoding: .utf8)) ?? ""
        let place = text.split(separator: " ").compactMap { Double($0) }
        guard place.count >= 4 else { return XCTFail("no fields: \(text)") }
        let first = password ? 2 : 0
        game.coordinate(withNormalizedOffset: CGVector(dx: place[first], dy: place[first + 1])).tap()
        sleep(2)
    }

    private func fill(login: Int, label: String) {
        let match = NSPredicate(format: "label CONTAINS[c] 'password' OR label CONTAINS[c] 'vault'")
        let keys = [game.keyboards.buttons, game.buttons, game.otherElements, springboard.buttons]
            .map { $0.matching(match) }
        picture(label + "-keyboard")
        tree(label + "-keyboard", [game])
        if let key = keys.lazy.flatMap(\.allElementsBoundByIndex).first(where: \.isHittable) {
            note("\(label): key \(key.label)")
            key.tap()
        } else {
            // The middle of the bar above the keys.
            let keyboard = game.keyboards.firstMatch
            let screen = game.frame
            let top = keyboard.exists ? keyboard.frame.minY : screen.height - 347
            note("\(label): no AutoFill key by name, touching the bar at \(top)")
            game.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: (top + 22) / screen.height)).tap()
        }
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
        tree(label + "-no-sheet", [game, springboard, provider])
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
