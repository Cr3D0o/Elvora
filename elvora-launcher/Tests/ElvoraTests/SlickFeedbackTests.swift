@testable import Elvora
import ElvoraCore
import AppKit
import XCTest

/// A tester's feedback of 11 November 2026 on the original launcher (Slick Daddy), on the Mac:
/// Home's profile picture opens the other profiles, the country is picked from a list by name,
/// a server's refusal is said in the launcher's language, and a paired device wears a sign of
/// what it is.
@MainActor
final class SlickFeedbackTests: XCTestCase {
    // MARK: Home's profile picture

    private func withProfiles() throws -> (AppModel, [LauncherProfile]) {
        let model = try LauncherFixture.model()
        let mira = model.profiles.add(name: "Mira", mode: .offline)
        let sol = model.profiles.add(name: "Sol", mode: .offline)
        model.profilesChanged()
        return (model, [mira, sol])
    }

    func testTheKeysReachThePictureAndItsListOfTheOtherProfiles() throws {
        let (model, others) = try withProfiles()
        XCTAssertEqual(model.switcherProfiles.map(\.id), others.map(\.id), "everyone but the profile playing")
        XCTAssertFalse(model.profileSwitcherShown)
        model.focus = .top(TopBar.lastIndex)
        XCTAssertTrue(model.handle(.right))
        XCTAssertEqual(model.focus, .switcher(0), "past the last button: the picture")
        XCTAssertTrue(model.profileSwitcherShown, "its list opens with the focus")
        XCTAssertTrue(model.handle(.down))
        XCTAssertEqual(model.focus, .switcher(1))
        _ = model.handle(.down)
        _ = model.handle(.down)
        XCTAssertEqual(model.focus, .switcher(3), "Add Profile, the last row")
        _ = model.handle(.down)
        XCTAssertEqual(model.focus, .switcher(3))
        _ = model.handle(.up)
        _ = model.handle(.up)
        _ = model.handle(.up)
        XCTAssertEqual(model.focus, .switcher(0))
        _ = model.handle(.left)
        XCTAssertEqual(model.focus, .top(TopBar.lastIndex))
        XCTAssertFalse(model.profileSwitcherShown)
    }

    func testBackAndEscCloseTheList() throws {
        let (model, _) = try withProfiles()
        model.focus = .switcher(1)
        XCTAssertTrue(model.handle(.back))
        XCTAssertEqual(model.focus, .tiles)
        XCTAssertFalse(model.profileSwitcherShown)
        // Opened by the pointer: Esc closes it before it asks to quit.
        model.hoverProfileSwitcher("picture", true)
        XCTAssertTrue(model.profileSwitcherShown)
        XCTAssertFalse(model.profileSwitcherHeld, "the pointer leaving closes it, no click needed")
        XCTAssertTrue(model.escape())
        XCTAssertFalse(model.profileSwitcherShown)
        XCTAssertNil(model.overlay, "not Quit Elvora?")
        // Opened by a click: held until a click elsewhere, which closes it.
        model.toggleProfileSwitcher()
        XCTAssertTrue(model.profileSwitcherHeld)
        model.closeProfileSwitcher()
        XCTAssertFalse(model.profileSwitcherShown)
        // A screen opened over it: it does not come back when that closes.
        model.toggleProfileSwitcher()
        model.open(.library)
        model.closeOverlay()
        XCTAssertFalse(model.profileSwitcherShown)
    }

    func testChoosingAProfileSwitchesToItAndTheLastRowAddsOne() throws {
        let (model, others) = try withProfiles()
        model.focus = .switcher(2)
        XCTAssertTrue(model.handle(.select))
        XCTAssertEqual(model.currentProfile?.id, others[1].id, "Sol plays now")
        XCTAssertEqual(model.focus, .tiles)
        XCTAssertFalse(model.profileSwitcherShown)
        XCTAssertFalse(model.switcherProfiles.contains { $0.id == others[1].id })
        model.focus = .switcher(model.switcherProfiles.count + 1)
        _ = model.handle(.select)
        XCTAssertEqual(model.overlay, .addProfile)
    }

    // MARK: Country

    func testTheCountryIsPickedFromAListByItsNameAndKeptAsItsCode() throws {
        let model = try LauncherFixture.model()
        var rows = model.countryRows()
        XCTAssertEqual(rows.map(\.id), ["together-country"])
        XCTAssertEqual(rows[0].detail, T.text(.togetherCountryChoose))
        guard case .action = rows[0].kind else { return XCTFail("no field to type a code in") }
        model.toggleCountryPicker()
        rows = model.countryRows()
        XCTAssertEqual(rows.count, 1 + 1 + 1 + 249, "the row, the search, None and every country")
        XCTAssertEqual(rows[1].id, "together-country-search")
        XCTAssertEqual(rows[2].title, T.text(.togetherCountryNone))
        XCTAssertTrue(rows.contains { $0.id == "together-country-DE" && $0.title == "🇩🇪 Germany" })
        model.searchCountries("germ")
        rows = model.countryRows()
        XCTAssertEqual(rows.map(\.id), ["together-country", "together-country-search", "together-country-DE"])
        model.searchCountries("qqqq")
        XCTAssertEqual(model.countryRows().last?.id, "together-country-nomatch")
        model.searchCountries("germ")
        guard case .action(_, let choose) = model.countryRows()[2].kind else { return XCTFail() }
        choose()
        XCTAssertEqual(model.profileDraft.country, "DE", "the two letters the server takes")
        rows = model.countryRows()
        XCTAssertEqual(rows.map(\.id), ["together-country"], "the list closed")
        XCTAssertEqual(rows[0].detail, "🇩🇪 Germany")
        // None clears it.
        model.toggleCountryPicker()
        guard case .action(_, let none) = model.countryRows()[2].kind else { return XCTFail() }
        none()
        XCTAssertEqual(model.profileDraft.country, "")
    }

    // MARK: A refusal in the launcher's language

    private func problem(_ code: String, title: String = "country: a country code like TR or DE") throws -> TogetherProblem {
        try JSONDecoder().decode(TogetherProblem.self, from: Data(#"{"status":400,"code":"\#(code)","title":"\#(title)"}"#.utf8))
    }

    func testAServersRefusalIsShownInEnglish() throws {
        let model = try LauncherFixture.model()
        let english: [(String, String)] = [
            ("bad_request", "That wasn't accepted. Check what you entered and try again."),
            ("session_revoked", "Your session has ended. Sign in again."),
            ("not_found", "That's no longer there."),
            ("internal", "Elvora had a problem. Try again in a moment."),
        ]
        for (code, text) in english {
            XCTAssertEqual(model.togetherMessage(try problem(code)), text, code)
        }
        XCTAssertEqual(model.togetherMessage(try problem("something_new", title: "A sentence in English")), "A sentence in English", "English is the server's own language")
        for code in ["bad_request", "unauthorized", "refresh_reused", "forbidden", "conflict", "full", "payload_too_large"] {
            XCTAssertFalse(model.togetherMessage(try problem(code)).contains("country code"), code)
        }
        // The codes with words of their own keep them.
        XCTAssertEqual(model.togetherMessage(try problem("handle_taken")), T.text(.togetherHandleTaken))
    }

    // MARK: Phones

    func testAPairedDeviceWearsItsKindAndABrowserPadIsNamed() throws {
        _ = try LauncherFixture.model()
        XCTAssertEqual(AppModel.phoneTitle("Android · Web"), "Android browser")
        XCTAssertEqual(AppModel.phoneTitle("Phone · Web"), "Phone browser")
        XCTAssertEqual(AppModel.phoneTitle("Utku's iPhone"), "Utku's iPhone", "the phone app's own name stays")
        XCTAssertFalse(AppModel.phoneTitle("Android · Web").contains("·"))
        XCTAssertEqual(AppModel.phoneSymbol("Android · Web"), AndroidGlyph.symbol)
        XCTAssertEqual(AppModel.phoneSymbol("iPhone · Web"), "iphone")
        XCTAssertEqual(AppModel.phoneSymbol("Utku's iPad"), "ipad")
        XCTAssertEqual(AppModel.phoneSymbol("Phone · Web"), "globe")
        XCTAssertEqual(AppModel.phoneSymbol("Pixel 8"), "smartphone")
        // The robot's head is drawn inside the box it is given.
        let box = CGRect(x: 0, y: 0, width: 20, height: 14)
        let drawn = AndroidGlyph().path(in: box).boundingRect
        XCTAssertFalse(drawn.isEmpty)
        XCTAssertTrue(box.insetBy(dx: -0.5, dy: -0.5).contains(drawn), "\(drawn)")
    }
}
