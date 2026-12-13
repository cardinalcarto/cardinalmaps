import CarPlay
import Testing
import UIKit
@testable import Runner

struct RunnerTests {

  @Test @MainActor
  func carPlayDestinationsShowPinsBeforeRecentSearches() {
    let scene = CarPlaySceneDelegate()
    let pins = [
      ["id": "saved/pinned/2", "name": "Work"],
      ["id": "saved/pinned/1", "name": "Home"],
    ]
    var places: [String: Any] = [
      "saved": ["title": "Saved places", "pinned": pins] as [String: Any],
      "pinnedTitle": "Pinned",
      "recentTitle": "Recent searches",
      "recent": [["id": "recent/3", "name": "Cafe"]],
    ]
    func sections(items: Int = 10, count: Int = 3) -> [CPListSection] {
      scene.placesSections(places, maximumItems: items, maximumSections: count)
    }
    func names(_ sections: [CPListSection]) -> [[String]] {
      sections.map { section in
        section.items.compactMap { ($0 as? CPListItem)?.text }
      }
    }

    #expect(sections().map(\.header) == [nil, "Pinned", "Recent searches"])
    #expect(names(sections()) == [["Saved places"], ["Work", "Home"], ["Cafe"]])
    #expect(names(sections(items: 2)) == [["Saved places"], ["Work"]])
    #expect(names(sections(count: 2)) == [["Saved places", "Work", "Home"], ["Cafe"]])
    #expect(names(sections(count: 1)) == [["Saved places", "Work", "Home", "Cafe"]])

    places["saved"] = ["title": "Saved places", "places": pins] as [String: Any]
    #expect(sections().map(\.header) == [nil, "Recent searches"])
    #expect(names(sections()) == [["Saved places"], ["Cafe"]])
    places["saved"] = ["title": "Saved places"]
    #expect(names(sections()) == [["Cafe"]])
    places["recent"] = []
    #expect(sections().isEmpty)
  }

  @Test @MainActor
  func carPlayMapAndGuidanceChangeTogether() {
    let map = UIViewController()
    let template = CPMapTemplate()

    CarPlaySceneDelegate.applyContentStyle(.dark, to: map, template: template)
    #expect(map.overrideUserInterfaceStyle == .dark)
    let night = template.guidanceBackgroundColor

    CarPlaySceneDelegate.applyContentStyle(.light, to: map, template: template)
    #expect(map.overrideUserInterfaceStyle == .light)
    #expect(template.guidanceBackgroundColor != night)

    CarPlaySceneDelegate.applyContentStyle(.unspecified, to: map, template: template)
    #expect(map.overrideUserInterfaceStyle == .dark)
    #expect(template.guidanceBackgroundColor == night)
  }

}
