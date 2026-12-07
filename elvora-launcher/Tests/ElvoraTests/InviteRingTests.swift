@testable import Elvora
import ElvoraCore
import XCTest

/// Incoming game, party and Play Together invitations are answered in their own panels: no toast,
/// no banner and no controller ring. The same goes for requests to join someone.
@MainActor
final class InviteRingTests: XCTestCase {
    /// The controller's motors: the patterns the launcher played.
    final class FakePad: HapticOutput {
        var played: [[HapticPulse]] = []
        func play(_ pulses: [HapticPulse]) { played.append(pulses) }
        func stop() {}
    }

    let mira: [String: Any] = ["userId": "f1", "handle": "mira", "displayName": "Mira", "avatar": NSNull()]
    var pad = FakePad()

    /// A fresh fake pad, in front and in hand.
    func usePad() {
        pad = FakePad()
        let haptics = HapticFeedback(output: pad, enabled: Feel.shared.vibration)
        haptics.launcherInFront = true
        haptics.padInUse = true
        Feel.shared.haptics = haptics
    }

    func event(_ type: String, _ data: [String: Any]) throws -> TogetherSocket.Event {
        TogetherSocket.Event(id: UUID().uuidString, type: type, json: try JSONSerialization.data(withJSONObject: data))
    }

    var invites: [(String, TogetherSocket.Event)] {
        get throws {
            let session: [String: Any] = ["id": "gs-lan", "kind": "lan", "partyId": "p1", "host": mira, "titleId": "PPSA00001",
                                          "gameVersion": "01.000", "engineBuild": "toolkit-1", "capacity": 4, "joinable": true, "players": [mira]]
            return [
                ("game invite", try event("game_session.invite", ["sessionId": "gs-mira", "from": mira, "titleId": "PPSA00001",
                                                                  "gameVersion": "01.000", "engineBuild": "toolkit-1"])),
                ("party invite", try event("party.invite", ["partyId": "p1", "from": mira, "size": 2])),
                ("Play Together offer", try event("game_session.started", ["partyId": "p1", "session": session])),
            ]
        }
    }

    var requests: [(String, TogetherSocket.Event)] {
        get throws {
            [
                ("looking-for-group request", try event("lfg.request", ["from": mira, "titleId": "PPSA00001", "via": "code"])),
                ("party request", try event("party.request", ["partyId": "p1", "from": mira, "via": "code"])),
                ("share play request", try event("share_play.request", ["sharePlayId": "sp1", "from": mira, "via": "code"])),
            ]
        }
    }

    func model() throws -> AppModel {
        let model = try LauncherFixture.model()
        model.previewOwnProfile(TogetherOwnProfile(handle: "robin", displayName: "Robin", bio: nil, avatar: nil, country: nil, handleChangeAt: nil, privacy: .standard))
        return model
    }

    func testInvitesDoNotAnnounceThemselves() throws {
        let kept = Feel.shared.haptics
        defer { Feel.shared.haptics = kept }
        let model = try model()
        usePad()
        for (name, invite) in try invites {
            model.togetherEvent(invite)
            XCTAssertNil(model.toast, "\(name): the invite is answered in its panel, not announced")
            XCTAssertEqual(pad.played, [], "\(name): no controller ring")
        }
        XCTAssertEqual(model.gameInvites.count, 1)
        XCTAssertEqual(model.playTogetherOffers.count, 1)
    }

    func testJoinRequestsDoNotAnnounceThemselves() throws {
        let kept = Feel.shared.haptics
        defer { Feel.shared.haptics = kept }
        let model = try model()
        usePad()
        for (name, request) in try requests {
            model.togetherEvent(request)
            XCTAssertNil(model.toast, "\(name): the request waits in Find Players, not over the launcher")
            XCTAssertEqual(pad.played, [], "\(name): no controller ring")
        }
    }
}
