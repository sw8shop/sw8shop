import XCTest

/// Their screenshots go to the folder in TEST_RUNNER_SHOTS.
final class Screens: XCTestCase {
    /// Adds the Mac that Bonjour shows as TEST_RUNNER_MAC, with TEST_RUNNER_MACUSER and TEST_RUNNER_MACPASSWORD, to an
    /// app without computers. TEST_RUNNER_EXPECT says what that Mac does: `password` lets the phone in, `off` refuses
    /// the connection, `closed` closes it at the first key, `nokey` takes the password but never the key, and `command`
    /// takes no password. Then the test writes the command to command.txt in TEST_RUNNER_SHOTS and taps Connect again
    /// until somebody has run it there.
    func testPair() throws {
        let env = ProcessInfo.processInfo.environment
        let folder = URL(fileURLWithPath: try XCTUnwrap(env["SHOTS"], "Set TEST_RUNNER_SHOTS to a folder."))
        func shot(_ name: String) throws {
            try XCUIScreen.main.screenshot().pngRepresentation.write(to: folder.appendingPathComponent("pair-\(name).png"))
        }

        let app = XCUIApplication()
        app.launchArguments = ["-privacy", "1"]
        app.launch()
        let add = app.webViews.buttons["Add a remote sw8shop…"]
        XCTAssert(add.waitForExistence(timeout: 20))
        add.tap()
        let mac = app.buttons[env["MAC"] ?? "Test Mac"]
        XCTAssert(mac.waitForExistence(timeout: 20))
        mac.tap()
        app.textFields["User name"].tap()
        app.textFields["User name"].typeText(env["MACUSER"] ?? "")
        try shot("add")
        let sheet = app.navigationBars["Add a remote sw8shop"]
        sheet.buttons["Connect"].tap()
        let expect = env["EXPECT"] ?? "password"
        if expect != "off" {
            let confirm = app.buttons["Connect to this computer"]
            XCTAssert(confirm.waitForExistence(timeout: 20))
            try shot("confirm")
            confirm.tap()
        }
        if expect == "password" || expect == "nokey" {
            let password = app.secureTextFields["Password"]
            XCTAssert(password.waitForExistence(timeout: 20))
            try shot("password")
            password.tap()
            password.typeText(env["MACPASSWORD"] ?? "")
            sheet.buttons["Connect"].tap()
        }
        let failures = [
            "off": "This computer takes no SSH", "closed": "The connection to the computer closed", "nokey": "does not take its key",
        ]
        if let failure = failures[expect] {
            XCTAssert(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", failure)).firstMatch
                .waitForExistence(timeout: 20))
            try shot(expect)
            return
        }
        switch expect {
        case "command":
            XCTAssert(app.buttons["Copy"].waitForExistence(timeout: 20))
            try shot("command")
            let command = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH 'sw8shop peer allow '")).firstMatch.label
            try command.write(to: folder.appendingPathComponent("command.txt"), atomically: true, encoding: .utf8)
            for _ in 0..<20 where sheet.exists {
                sheet.buttons["Connect again"].tap()
                sleep(3)
            }
        default:
            break
        }
        XCTAssert(sheet.waitForNonExistence(timeout: 20))
        sleep(5)
        try shot("paired")
    }

    /// Runs the steps in TEST_RUNNER_STEPS, separated by `;`, on the data that the app has. A point is a part of the
    /// screen, from 0 to 1.
    /// - `tap:Label`, `press:Label`: taps or holds an element of the page or the app with that label, alone or before a comma.
    /// - `at:0.5,0.9`, `hold:0.5,0.9`, `drag:0.5,0.8,0.5,0.2`, `pinch:2`: taps or holds a point, drags to another, zooms.
    /// - `type:text`, `field:text`, `field:Name=text`: types, also into the first text field or the one with that name.
    /// - `wait:3`, `away:3`: waits, or leaves the app for so many seconds.
    /// - `system:Allow`: taps in a view of iOS itself.
    /// - `shot:name`, `tree:name`: saves a screenshot or the elements.
    func testSteps() throws {
        let env = ProcessInfo.processInfo.environment
        let folder = URL(fileURLWithPath: try XCTUnwrap(env["SHOTS"], "Set TEST_RUNNER_SHOTS to a folder."))
        let app = XCUIApplication()
        app.launchArguments = ["-privacy", "1"]
        app.launch()
        sleep(3)
        func point(_ x: Double, _ y: Double) -> XCUICoordinate { app.coordinate(withNormalizedOffset: CGVector(dx: x, dy: y)) }
        for step in (env["STEPS"] ?? "").split(separator: ";") {
            let (verb, rest) = (step.prefix { $0 != ":" }, String(step.drop { $0 != ":" }.dropFirst()))
            let numbers = rest.split(separator: ",").compactMap { Double($0) }
            let element = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@ OR label BEGINSWITH %@", rest, rest + ",")).firstMatch
            switch verb {
            case "tap":
                XCTAssert(element.waitForExistence(timeout: 15), "no \(rest)")
                element.tap()
            case "press":
                XCTAssert(element.waitForExistence(timeout: 15), "no \(rest)")
                element.press(forDuration: 0.8)
            case "field":
                let named = rest.split(separator: "=", maxSplits: 1).map(String.init)
                let field = named.count == 2 ? app.textFields[named[0]] : app.textFields.firstMatch
                XCTAssert(field.waitForExistence(timeout: 15), "no field")
                field.tap()
                field.typeText(named.last!)
            case "at": point(numbers[0], numbers[1]).tap()
            case "hold": point(numbers[0], numbers[1]).press(forDuration: 1)
            case "pinch": app.pinch(withScale: numbers[0], velocity: 2)
            case "drag":
                point(numbers[0], numbers[1]).press(forDuration: 0.05, thenDragTo: point(numbers[2], numbers[3]))
            case "away":
                XCUIDevice.shared.press(.home)
                sleep(UInt32(rest) ?? 1)
                app.activate()
            case "system":
                let all = XCUIApplication(bundleIdentifier: "com.apple.springboard").descendants(matching: .any)
                let exact = all.matching(NSPredicate(format: "label == %@", rest)).firstMatch
                (exact.exists ? exact : all.matching(NSPredicate(format: "label CONTAINS %@", rest)).firstMatch).tap()
            case "type": app.typeText(rest)
            case "wait": sleep(UInt32(rest) ?? 1)
            case "shot":
                try XCUIScreen.main.screenshot().pngRepresentation.write(to: folder.appendingPathComponent("\(rest).png"))
            case "tree": try app.debugDescription.write(to: folder.appendingPathComponent("\(rest).txt"), atomically: true, encoding: .utf8)
            default: XCTFail("no step \(verb)")
            }
        }
    }
}
