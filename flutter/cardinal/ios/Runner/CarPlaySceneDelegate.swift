import CarPlay
import CoreText
import Flutter
import MapKit
import UIKit
import os

/// A car's screen: the trip the phone is navigating, in CarPlay's map template, over
/// the app's own map.
///
/// The map is Flutter's, drawn by an engine of its own (`car_screen.dart`, started at
/// `carMain`) in the window CarPlay gives navigation apps: Flutter on iOS shows one
/// view an engine, and the phone's engine has the phone's screen. That engine gets no
/// plugins: several of the app's keep one channel for the whole app, which a second
/// registration would take from the phone's engine.
///
/// Everything else is CarPlay's templates, filled from what the phone's engine says of
/// the trip (`car_trip.dart`, through `CarPlayBridge`):
///
/// - on the route, the next maneuver, with its icon from the app's icon font and the
///   distance to it, and the trip's distance and time left, as a navigation session,
///   which also feeds the instrument cluster and head-up display of cars that have
///   them;
/// - otherwise the session is paused with what the phone's status card says: waiting
///   for GPS, off the route, finding a new route, arrived;
/// - End in the navigation bar, and map buttons to mute and to show the rest of the
///   trip or follow again.
///
/// With no trip the map follows where you are (free drive, drawn by the car's map from
/// `here`), and the navigation bar has Destinations, when the phone offers any places
/// (`car_destinations.dart`). Destinations opens with a row for Saved places, then the
/// pinned places and recent searches. A place chosen shows CarPlay's spinner while
/// the phone finds directions. The trip then starts or the row shows why it couldn't.
final class CarPlaySceneDelegate: UIResponder, CPTemplateApplicationSceneDelegate {
  private let bridge = CarPlayBridge.shared
  private var interface: CPInterfaceController?
  private var window: CPWindow?
  private var engine: FlutterEngine?
  private var template: CPMapTemplate?

  private var session: CPNavigationSession?
  private var cpTrip: CPTrip?
  private var maneuver: CPManeuver?

  /// What the maneuver, its distance, the pause and the buttons were last made from,
  /// so each is told to CarPlay only when it changes.
  private var maneuverKey: String?
  private var maneuverDistanceKey: String?
  private var pauseKey: String?
  private var tripEstimateKey: String?
  private var buttonsKey: String?

  /// Whether the map shows the rest of the trip rather than following.
  private var overview = false

  /// Destinations, and the lists of saved places opened from it, each by the ID of
  /// the list it shows (nil for the top), while pushed (or until made again).
  private var placesList: CPListTemplate?
  private var savedLists: [(id: String?, template: CPListTemplate)] = []

  /// The place chosen, while the phone finds directions to it, with what stops its
  /// row's spinner.
  private var finding: (id: String, done: () -> Void)?

  private var confirmation: ((Bool) -> Void)?

  /// Whether the lists changed while directions were being found: they're filled again
  /// once they're found, or not.
  private var listsChanged = false

  /// Whether a list is being pushed: a second tap meanwhile, before the first's list is
  /// on top, would push it again, and one more level past CarPlay's five templates,
  /// which it throws for.
  private var pushing = false

  private func push(_ list: CPListTemplate) {
    guard let interface else { return }
    pushing = true
    interface.pushTemplate(list, animated: true) { [weak self] _, _ in
      self?.pushing = false
    }
  }

  /// The place last chosen, and why it couldn't be got to, shown under its name.
  private var chosen: String?
  private var failed: String?

  func templateApplicationScene(
    _ templateApplicationScene: CPTemplateApplicationScene,
    didConnect interfaceController: CPInterfaceController,
    to window: CPWindow
  ) {
    interface = interfaceController
    self.window = window

    // The app's engine sends the map and the trip: started here if the phone's scene
    // hasn't started it, as when CarPlay launches the app by itself. Its `CarLink` asks
    // whether a car is connected as it starts (`hello`).
    _ = AppDelegate.engine
    let engine = CarFlutterEngine(name: "cardinal.carplay")
    engine.follow(templateApplicationScene)
    // The engine's frame clock and its view's are made as they start: on the car's
    // screen, they tick while the phone's is off.
    let controller = CarDisplayLinks.tied(to: window.screen) {
      engine.run(withEntrypoint: "carMain")
      let controller = CarFlutterViewController(engine: engine, nibName: nil, bundle: nil)
      controller.loadViewIfNeeded()
      return controller
    }
    bridge.attachScreen(messenger: engine.binaryMessenger)
    controller.follow(templateApplicationScene)
    bridge.onDrawn = { [weak controller] in controller?.drawn() }
    self.engine = engine

    let template = CPMapTemplate()
    template.automaticallyHidesNavigationBar = false
    var style = UIUserInterfaceStyle.dark
    if #available(iOS 15.4, *) { style = templateApplicationScene.contentStyle }
    Self.applyContentStyle(style, to: controller, template: template)
    window.rootViewController = controller
    self.template = template
    interfaceController.setRootTemplate(template, animated: false, completion: nil)

    bridge.onTrip = { [weak self] trip in self?.show(trip) }
    bridge.onPlaces = { [weak self] _ in self?.placesChanged() }
    bridge.onConfirmDirections = { [weak self] words, answer in
      guard let self else { return answer(false) }
      self.confirmDirections(words, answer: answer)
    }
    bridge.onDirections = { [weak self] directions in
      self?.directionsFailed(directions?["status"] as? String)
    }
    bridge.setConnected(true)
  }

  /// Flutter reports its controller's appearance as platform brightness to CarScreen.
  /// The window can stay dark even when CarPlay asks for light content. Use the same
  /// style for the map and maneuver panel, falling back to dark when unspecified.
  static func applyContentStyle(
    _ style: UIUserInterfaceStyle, to map: UIViewController, template: CPMapTemplate
  ) {
    let light = style == .light
    map.overrideUserInterfaceStyle = light ? .light : .dark
    // CarPlay's default panel is glaring red at night. The light color matches its
    // glass over the light driving map, sampled from the car's screen.
    template.guidanceBackgroundColor = light
      ? UIColor(red: 245 / 255, green: 243 / 255, blue: 236 / 255, alpha: 1)
      : UIColor(red: 0.17, green: 0.17, blue: 0.18, alpha: 1)
  }

  /// The car went light or dark, as by the time of day or its headlights.
  @available(iOS 15.4, *)
  func contentStyleDidChange(_ contentStyle: UIUserInterfaceStyle) {
    guard let controller = window?.rootViewController, let template else { return }
    Self.applyContentStyle(contentStyle, to: controller, template: template)
  }

  func templateApplicationScene(
    _ templateApplicationScene: CPTemplateApplicationScene,
    didDisconnect interfaceController: CPInterfaceController,
    from window: CPWindow
  ) {
    bridge.onTrip = nil
    bridge.onDrawn = nil
    bridge.onPlaces = nil
    bridge.onDirections = nil
    bridge.onConfirmDirections = nil
    finishConfirmation(false)
    listsChanged = false
    pushing = false
    stopFinding()
    placesList = nil
    savedLists = []
    chosen = nil
    failed = nil
    // Of the template that's gone: the next one's buttons are set anew.
    buttonsKey = nil
    bridge.setConnected(false)
    bridge.detachScreen()
    forgetSession()
    window.rootViewController = nil
    engine?.destroyContext()
    engine = nil
    template = nil
    interface = nil
    self.window = nil
  }

  // MARK: Requests from other apps

  /// Directions asked for from the car, as by Siri, go to the phone's engine, which
  /// shows them as it does any (see `MapRequests`).
  func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    MapRequests.shared.open(connectionOptions.urlContexts.map(\.url))
  }

  func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
    MapRequests.shared.open(URLContexts.map(\.url))
  }

  // MARK: The trip

  private func show(_ trip: [String: Any]?) {
    guard let template else { return }
    guard let trip else {
      session?.finishTrip()
      forgetSession()
      showButtons(nil)
      return
    }
    if session == nil {
      // Started from Destinations, or on the phone while it was open: back to the
      // map to show it.
      if confirmation != nil {
        interface?.dismissTemplate(animated: false, completion: nil)
        finishConfirmation(false)
      }
      stopFinding()
      chosen = nil
      failed = nil
      if (interface?.templates.count ?? 0) > 1 {
        interface?.popToRootTemplate(animated: true, completion: nil)
      }
      begin(trip, in: template)
    }
    showButtons(trip)
    if let instruction = trip["instruction"] as? String {
      guide(trip, instruction: instruction)
    } else {
      pause(trip)
    }
    showTripEstimates(trip, in: template)
  }

  private func begin(_ trip: [String: Any], in template: CPMapTemplate) {
    let name = trip["destination"] as? String
    let destination: MKMapItem
    if let to = trip["to"] as? [String: Any], let lat = number(to["lat"]),
      let lng = number(to["lng"])
    {
      destination = MKMapItem(
        placemark: MKPlacemark(coordinate: CLLocationCoordinate2D(latitude: lat, longitude: lng)))
    } else {
      destination = MKMapItem()
    }
    destination.name = name
    let choice = CPRouteChoice(
      summaryVariants: [name ?? ""], additionalInformationVariants: [],
      selectionSummaryVariants: [])
    let cpTrip = CPTrip(
      origin: MKMapItem.forCurrentLocation(), destination: destination, routeChoices: [choice])
    self.cpTrip = cpTrip
    session = template.startNavigationSession(for: cpTrip)
  }

  private func forgetSession() {
    session = nil
    cpTrip = nil
    maneuver = nil
    maneuverKey = nil
    maneuverDistanceKey = nil
    pauseKey = nil
    tripEstimateKey = nil
    overview = false
  }

  /// Shows the next maneuver, or just its distance if it's the one already showing.
  private func guide(_ trip: [String: Any], instruction: String) {
    guard let session else { return }
    let estimates = self.estimates(trip["toManeuver"], seconds: trip["toManeuverSeconds"])
    let distanceKey = String(describing: trip["toManeuver"])
    let key = [
      String(describing: trip["route"]), String(describing: trip["step"]), instruction,
      String(describing: trip["glyph"]),
    ].joined(separator: "|")
    // A maneuver set again also takes the session out of a pause.
    if key != maneuverKey || pauseKey != nil {
      let maneuver = CPManeuver()
      maneuver.instructionVariants = [instruction]
      if let glyph = number(trip["glyph"]) {
        maneuver.symbolImage = ManeuverGlyph.image(codePoint: UInt32(glyph))
      }
      maneuver.initialTravelEstimates = estimates
      session.upcomingManeuvers = [maneuver]
      self.maneuver = maneuver
      maneuverKey = key
      maneuverDistanceKey = distanceKey
      pauseKey = nil
    } else if distanceKey != maneuverDistanceKey, let maneuver, let estimates {
      session.updateEstimates(estimates, for: maneuver)
      maneuverDistanceKey = distanceKey
    }
  }

  /// Pauses the session with what the phone's status card says, in the maneuver's
  /// place.
  private func pause(_ trip: [String: Any]) {
    guard let session else { return }
    let status = trip["status"] as? String
    let state = trip["state"] as? String ?? ""
    let key = "\(state)|\(status ?? "")"
    guard key != pauseKey else { return }
    let reason: CPNavigationSession.PauseReason
    switch state {
    case "arrived": reason = .arrived
    case "acquiring": reason = .locating
    case "rerouting": reason = .rerouting
    case "offRoute": reason = .proceedToRoute
    default: reason = .loading
    }
    session.pauseTrip(for: reason, description: status)
    pauseKey = key
    maneuverKey = nil
    maneuverDistanceKey = nil
  }

  private func showTripEstimates(_ trip: [String: Any], in template: CPMapTemplate) {
    guard let cpTrip else { return }
    let key =
      "\(String(describing: trip["remaining"]))|\(Int(number(trip["remainingSeconds"]) ?? 0) / 60)"
    guard key != tripEstimateKey,
      let estimates = self.estimates(trip["remaining"], seconds: trip["remainingSeconds"])
    else { return }
    template.updateEstimates(estimates, for: cpTrip)
    tripEstimateKey = key
  }

  // MARK: Buttons

  /// End while there's a trip, with the mute and overview buttons; Destinations
  /// otherwise, if there are places to offer.
  private func showButtons(_ trip: [String: Any]?) {
    guard let template else { return }
    guard let trip else {
      let title = hasPlaces ? bridge.places?["title"] as? String : nil
      let key = title.map { "places|\($0)" }
      guard key != buttonsKey else { return }
      buttonsKey = key
      template.mapButtons = []
      template.trailingNavigationBarButtons = []
      template.leadingNavigationBarButtons =
        title.map { title in
          [CPBarButton(title: title) { [weak self] _ in self?.openPlaces() }]
        } ?? []
      return
    }
    let muted = trip["muted"] as? Bool ?? false
    let end = trip["end"] as? String ?? "End"
    let arrived = trip["state"] as? String == "arrived"
    let key = "\(muted)|\(overview)|\(end)|\(arrived)"
    guard key != buttonsKey else { return }
    buttonsKey = key

    template.leadingNavigationBarButtons = []
    template.trailingNavigationBarButtons = [
      CPBarButton(title: end) { [weak self] _ in self?.bridge.endTrip() }
    ]

    let mute = CPMapButton { [weak self] _ in self?.bridge.setMuted(!muted) }
    mute.image = UIImage(systemName: muted ? "speaker.slash.fill" : "speaker.wave.2.fill")

    let camera = CPMapButton { [weak self] _ in
      guard let self else { return }
      self.overview.toggle()
      self.bridge.setOverview(self.overview)
      // The button changes with the next message of the trip, a second off at most;
      // sooner if it's made again now.
      self.buttonsKey = nil
      self.showButtons(self.bridge.trip)
    }
    camera.image = UIImage(systemName: overview ? "location.fill" : "map.fill")

    // Once arrived the map shows the destination, and there's nothing to follow.
    template.mapButtons = arrived ? [mute] : [mute, camera]
  }

  // MARK: Destinations

  /// The saved places, if there are any: `{title, pinned, lists, places}`, each of its lists
  /// `{id, name, places, lists}`, as Saved has them (`car_destinations.dart`).
  private func savedPlaces(in places: [String: Any]?) -> [String: Any]? {
    guard let saved = places?["saved"] as? [String: Any],
      !rows(saved, "pinned").isEmpty || !rows(saved, "places").isEmpty
        || !rows(saved, "lists").isEmpty
    else { return nil }
    return saved
  }

  private var hasPlaces: Bool {
    !rows(bridge.places, "recent").isEmpty || savedPlaces(in: bridge.places) != nil
  }

  private func rows(_ list: [String: Any]?, _ key: String) -> [[String: Any]] {
    (list?[key] as? [Any] ?? []).compactMap { $0 as? [String: Any] }
  }

  /// The saved places' top (nil), or the list of theirs with this ID.
  private func savedList(_ id: String?) -> [String: Any]? {
    guard let saved = savedPlaces(in: bridge.places) else { return nil }
    guard let id else { return saved }
    func find(_ list: [String: Any]) -> [String: Any]? {
      for child in rows(list, "lists") {
        if child["id"] as? String == id { return child }
        if let found = find(child) { return found }
      }
      return nil
    }
    return find(saved)
  }

  /// Every saved place's ID, at every level.
  private func savedIDs(_ list: [String: Any]?) -> [String] {
    (rows(list, "pinned") + rows(list, "places")).compactMap { $0["id"] as? String }
      + rows(list, "lists").flatMap(savedIDs)
  }

  private func openPlaces() {
    // Once: a second tap, before the first's list is shown, would push another.
    guard !pushing, let template, interface?.topTemplate === template else { return }
    let list = CPListTemplate(
      title: bridge.places?["title"] as? String, sections: placesSections(bridge.places))
    placesList = list
    savedLists = []
    push(list)
  }

  /// Opens the saved places' top (nil), or one of their lists.
  private func openSaved(_ id: String?) {
    guard !pushing, let saved = savedList(id) else { return }
    let title = (id == nil ? saved["title"] : saved["name"]) as? String
    let list = CPListTemplate(title: title, sections: [section(saved)])
    // Those deeper than the one it's opened from are no longer shown.
    if let interface {
      savedLists.removeAll { !interface.templates.contains($0.template) }
    }
    savedLists.append((id, list))
    push(list)
  }

  /// The car's row limit is shared across all sections, with pins ahead of recents.
  func placesSections(
    _ places: [String: Any]?,
    maximumItems: Int = CPListTemplate.maximumItemCount,
    maximumSections: Int = CPListTemplate.maximumSectionCount
  ) -> [CPListSection] {
    guard maximumSections > 0 else { return [] }
    var remaining = maximumItems
    var groups: [(header: String?, items: [CPListItem])] = []
    func add(_ items: [CPListItem], header: String? = nil) {
      guard remaining > 0, !items.isEmpty else { return }
      let shown = Array(items.prefix(remaining))
      groups.append((header, shown))
      remaining -= shown.count
    }

    if let saved = savedPlaces(in: places) {
      add([listRow(title: saved["title"] as? String ?? "", id: nil)])
      add(rows(saved, "pinned").compactMap(item), header: places?["pinnedTitle"] as? String)
    }
    add(rows(places, "recent").compactMap(item), header: places?["recentTitle"] as? String)

    // With only two sections, keep Saved and its pins together. With one, keep all rows.
    while groups.count > maximumSections {
      let first = groups.removeFirst()
      groups[0].items.insert(contentsOf: first.items, at: 0)
      groups[0].header = nil
    }
    return groups.map {
      CPListSection(items: $0.items, header: $0.header, sectionIndexTitle: nil)
    }
  }

  /// A list of saved places: the pinned places (at the top only), the lists in it, then
  /// its places.
  private func section(_ list: [String: Any]) -> CPListSection {
    // Only the top has pinned places, which come first.
    let pinned = rows(list, "pinned").compactMap(item)
    let lists = rows(list, "lists").compactMap { child -> CPListItem? in
      guard let id = child["id"] as? String else { return nil }
      return listRow(title: child["name"] as? String ?? "", id: id)
    }
    let places = rows(list, "places").compactMap(item)
    return CPListSection(
      items: Array((pinned + lists + places).prefix(CPListTemplate.maximumItemCount)))
  }

  /// A row that opens a list of saved places.
  private func listRow(title: String, id: String?) -> CPListItem {
    let row = CPListItem(text: title, detailText: nil)
    row.accessoryType = .disclosureIndicator
    row.handler = { [weak self] _, done in
      self?.openSaved(id)
      done()
    }
    return row
  }

  /// A place's row: its name, and the line under it, or why it couldn't be got to.
  private func item(_ place: [String: Any]) -> CPListItem? {
    guard let id = place["id"] as? String, let name = place["name"] as? String,
      !name.isEmpty
    else { return nil }
    let detail = id == chosen && failed != nil ? failed : place["detail"] as? String
    let item = CPListItem(text: name, detailText: detail)
    item.handler = { [weak self] _, done in self?.choose(id, done: done) }
    return item
  }

  /// Asks the phone for directions to the place; its row's spinner shows until the
  /// trip starts or the phone says why not.
  private func choose(_ id: String, done: @escaping () -> Void) {
    guard finding == nil, bridge.trip == nil else { return done() }
    // Why the last place couldn't be got to goes from under it, once this one's found
    // (or not): filling the lists now would take this row's spinner.
    let wasFailed = failed != nil
    chosen = id
    failed = nil
    finding = (id, done)
    if wasFailed { listsChanged = true }
    bridge.go(id)
  }

  private func confirmDirections(_ words: [String: String], answer: @escaping (Bool) -> Void) {
    guard let interface, finding != nil, let message = words["status"],
      let cancel = words["cancel"], let proceed = words["proceed"]
    else {
      stopFinding()
      return answer(false)
    }
    confirmation = answer
    let alert = CPAlertTemplate(titleVariants: [message], actions: [
      CPAlertAction(title: cancel, style: .cancel) { [weak self] _ in
        self?.finishConfirmation(false)
      },
      CPAlertAction(title: proceed, style: .default) { [weak self] _ in
        self?.finishConfirmation(true)
      },
    ])
    interface.presentTemplate(alert, animated: true) { [weak self] shown, _ in
      if !shown { self?.finishConfirmation(false) }
    }
  }

  private func finishConfirmation(_ proceed: Bool) {
    guard let answer = confirmation else { return }
    confirmation = nil
    if !proceed { stopFinding() }
    answer(proceed)
  }

  private func stopFinding() {
    finding?.done()
    finding = nil
    if listsChanged { updateLists() }
  }

  /// Why the place chosen couldn't be got to, shown under its name; nil once past.
  private func directionsFailed(_ status: String?) {
    guard let status, !status.isEmpty else { return }
    stopFinding()
    failed = status
    updateLists()
  }

  /// The phone's places changed: the lists follow, and close if they're emptied or
  /// gone.
  private func placesChanged() {
    if let chosen,
      !rows(bridge.places, "recent").contains(where: { $0["id"] as? String == chosen }),
      !savedIDs(savedPlaces(in: bridge.places)).contains(chosen)
    {
      self.chosen = nil
      failed = nil
    }
    if bridge.trip == nil { showButtons(nil) }
    guard let interface else { return }
    if !hasPlaces {
      if interface.templates.count > 1 {
        interface.popToRootTemplate(animated: true, completion: nil)
      }
    } else if let gone = savedLists.firstIndex(where: {
      interface.templates.contains($0.template) && savedList($0.id) == nil
    }) {
      // Back to the list it was opened from.
      let back = gone == 0 ? placesList : savedLists[gone - 1].template
      if let back, interface.templates.contains(back) {
        interface.pop(to: back, animated: true, completion: nil)
      } else {
        interface.popToRootTemplate(animated: true, completion: nil)
      }
      savedLists.removeSubrange(gone...)
    }
    updateLists()
  }

  /// Fills the lists again from what's kept; not while the phone finds directions, as
  /// the chosen row's spinner would go with it, but once it's done (`stopFinding`).
  /// Other places can't be chosen meanwhile (`choose`): the phone would ignore them and
  /// go on to the first.
  private func updateLists() {
    guard finding == nil else {
      listsChanged = true
      return
    }
    listsChanged = false
    placesList?.updateSections(placesSections(bridge.places))
    for (id, template) in savedLists {
      if let list = savedList(id) { template.updateSections([section(list)]) }
    }
  }

  // MARK: Reading the trip

  private func number(_ value: Any?) -> Double? {
    (value as? NSNumber)?.doubleValue
  }

  /// A distance as the phone rounded it (`value` of `unit`) and a time in seconds, as
  /// CarPlay takes them.
  private func estimates(_ distance: Any?, seconds: Any?) -> CPTravelEstimates? {
    guard let distance = distance as? [String: Any], let value = number(distance["value"])
    else { return nil }
    let unit: UnitLength
    switch distance["unit"] as? String {
    case "feet": unit = .feet
    case "miles": unit = .miles
    case "kilometers": unit = .kilometers
    default: unit = .meters
    }
    return CPTravelEstimates(
      distanceRemaining: Measurement(value: value, unit: unit),
      timeRemaining: number(seconds) ?? 0)
  }
}

/// The car's Flutter engine, its GPU on while the car's screen shows it.
///
/// An engine in an app turns its GPU off as the app goes into the background, and
/// starts with it off in an app that's in the background (`isGpuDisabled`, Flutter
/// 3.47.9). The app is in the
/// background whenever its phone scene is, as with the phone locked or CarPlay
/// launching the app by itself, the car's screen showing or not: the car's map froze,
/// or never showed, until the phone was unlocked. Here the GPU follows the car's scene
/// instead.
final class CarFlutterEngine: FlutterEngine {
  private static let log = Logger(subsystem: "com.cardinalcarto.cardinal", category: "CarPlay")

  private weak var carScene: UIScene?
  private var sceneObservers: [NSObjectProtocol] = []

  /// Follows the car's scene: called before the engine runs, which sets the GPU.
  func follow(_ scene: UIScene) {
    carScene = scene
    let center = NotificationCenter.default
    sceneObservers = [
      center.addObserver(
        forName: UIScene.didEnterBackgroundNotification, object: scene, queue: .main
      ) { [weak self] _ in self?.setGpu(disabled: true, for: "the car's screen went") },
      center.addObserver(
        forName: UIScene.willEnterForegroundNotification, object: scene, queue: .main
      ) { [weak self] _ in self?.setGpu(disabled: false, for: "the car's screen came") },
    ]
  }

  deinit {
    sceneObservers.forEach(NotificationCenter.default.removeObserver)
  }

  /// Set by Flutter as the app comes and goes, and as the engine starts: the GPU stays
  /// on while the car's scene isn't in the background.
  override var isGpuDisabled: Bool {
    get { super.isGpuDisabled }
    set {
      let carShown = carScene.map { $0.activationState != .background } ?? false
      if newValue && carShown {
        Self.log.notice("The app went to the background, but the car's map draws on")
      }
      super.isGpuDisabled = newValue && !carShown
    }
  }

  private func setGpu(disabled: Bool, for change: String) {
    Self.log.notice("\(change, privacy: .public): GPU \(disabled ? "off" : "on", privacy: .public)")
    super.isGpuDisabled = disabled
  }
}

/// Display links that tick with the car's screen.
///
/// Flutter makes its frame clock (`VSyncClient`) and its Metal layer's with
/// `CADisplayLink(target:selector:)`, which ticks with the phone's screen: with the
/// phone locked its screen is off, it stops, and so did the car's map. Flutter has no
/// way to be given another, so while the car's engine and view start, that call is
/// answered with the car screen's display link instead (`UIScreen.displayLink`), and
/// put back after. Everything here is on the main thread, where Flutter starts an
/// engine and makes its view.
enum CarDisplayLinks {
  private static let log = Logger(subsystem: "com.cardinalcarto.cardinal", category: "CarPlay")

  static func tied<T>(to screen: UIScreen, _ body: () -> T) -> T {
    let selector = NSSelectorFromString("displayLinkWithTarget:selector:")
    guard let method = class_getClassMethod(CADisplayLink.self, selector) else {
      log.error("No CADisplayLink factory: the car's map stops with the phone's screen")
      return body()
    }
    typealias Make = @convention(c) (AnyClass, Selector, AnyObject, Selector) -> CADisplayLink
    let original = method_getImplementation(method)
    let make = unsafeBitCast(original, to: Make.self)
    var inside = false
    var tied = 0
    let replacement: @convention(block) (AnyClass, AnyObject, Selector) -> CADisplayLink = {
      type, target, action in
      // UIScreen's own may make its link this way.
      if inside { return make(type, selector, target, action) }
      inside = true
      defer { inside = false }
      guard let link = screen.displayLink(withTarget: target, selector: action) else {
        return make(type, selector, target, action)
      }
      tied += 1
      return link
    }
    let block = imp_implementationWithBlock(replacement)
    method_setImplementation(method, block)
    let result = body()
    method_setImplementation(method, original)
    imp_removeBlock(block)
    if tied == 0 {
      log.error("No display link was made for the car: its map stops with the phone's screen")
    } else {
      log.notice("\(tied, privacy: .public) display links tick with the car's screen")
    }
    return result
  }
}

/// The car's Flutter view, told which screen it's on.
///
/// Flutter takes the screen, and from it the pixel scale, from the window's
/// `windowScene`, in two places: the view controller, for the size it tells the
/// engine, and the view (`-[FlutterView screen]`), for its Metal layer's
/// `contentsScale`. A `CPWindow` has no `windowScene`: its scene is a
/// `CPTemplateApplicationScene`, a `UIScene` but not a `UIWindowScene`. So both scales
/// were 0. With the controller's at 0 the engine measured the car 0 by 0 pixels and
/// made no surface; with the layer's at 0 the frames it then drew showed nothing. Both
/// left CarPlay's empty glass.
///
/// `flutterScreenIfViewLoaded` is Flutter's own (a private category on
/// `UIViewController`, Flutter 3.47.9), called through Objective-C, so this one
/// answers in its place with the window's screen, the car's. `FlutterView` is private
/// and made by the controller, so its layer's scale is set again after each of its
/// layouts, which set it to 0: UIKit calls `viewDidLayoutSubviews` right after.
///
/// It also follows the car's scene in and out of the foreground, not the app. A
/// controller in an app follows the app's notifications (`UIApplication…`), and an app
/// whose phone scene is in the background is in the background, the car's showing or
/// not: the controller then let go of its surface and told the engine it was paused,
/// and the car's map froze until the app was opened on the phone. Here the app's are
/// ignored (Flutter's handlers, answered in their place as above), and the car scene's
/// call what they would have (`appOrScene…`, Flutter's own, private).
final class CarFlutterViewController: FlutterViewController {
  private static let log = Logger(subsystem: "com.cardinalcarto.cardinal", category: "CarPlay")

  @objc func flutterScreenIfViewLoaded() -> UIScreen? {
    viewIfLoaded?.window?.screen
  }

  // The app's comings and goings, which aren't the car's.
  @objc(applicationBecameActive:) func applicationBecameActive(_ notification: Notification) {}
  @objc(applicationWillResignActive:) func applicationWillResignActive(
    _ notification: Notification
  ) {}
  @objc(applicationDidEnterBackground:) func applicationDidEnterBackground(
    _ notification: Notification
  ) {}
  @objc(applicationWillEnterForeground:) func applicationWillEnterForeground(
    _ notification: Notification
  ) {}

  private var sceneObservers: [NSObjectProtocol] = []

  /// Follows the car's scene: what Flutter does as an app or scene comes and goes, as
  /// this one does.
  func follow(_ scene: UIScene) {
    let center = NotificationCenter.default
    let transitions: [(Notification.Name, String)] = [
      (UIScene.didActivateNotification, "appOrSceneBecameActive"),
      (UIScene.willDeactivateNotification, "appOrSceneWillResignActive"),
      (UIScene.didEnterBackgroundNotification, "appOrSceneDidEnterBackground"),
      (UIScene.willEnterForegroundNotification, "appOrSceneWillEnterForeground"),
    ]
    sceneObservers = transitions.compactMap { name, method in
      let selector = Selector(method)
      guard responds(to: selector) else {
        // A Flutter that's renamed it: the car's map won't pause and resume with the car.
        Self.log.error("Flutter has no \(method, privacy: .public)")
        return nil
      }
      return center.addObserver(forName: name, object: scene, queue: .main) {
        [weak self] _ in
        Self.log.info("The car's scene: \(method, privacy: .public)")
        _ = self?.perform(selector)
      }
    }
  }

  deinit {
    sceneObservers.forEach(NotificationCenter.default.removeObserver)
    watchdog?.invalidate()
    shownObservation?.invalidate()
  }

  // MARK: Watchdog

  /// When the car's map last said it drew frames, and when the picture on the car's
  /// screen (the layer's contents, Flutter's latest frame) last changed.
  private var lastDrawn: CFTimeInterval = 0
  private var lastShown: CFTimeInterval = 0
  private var shownObservation: NSKeyValueObservation?
  private var watchdog: Timer?
  private var stalled = false

  /// The car's map drew frames (`car_screen.dart`): they should be on the car's screen
  /// within a frame or two. A watchdog checks they are, and logs when they aren't: as
  /// when Flutter's layer has no texture left to draw into, or the controller let go of
  /// its surface, which it also logs.
  func drawn() {
    lastDrawn = CACurrentMediaTime()
    // Only Flutter's own layer sets its contents to each frame; a plain CAMetalLayer,
    // which Flutter can be told to use (`FLTUseFlutterMetalLayer`), presents them
    // without, and would seem never to show one.
    guard watchdog == nil, let layer = viewIfLoaded?.layer,
      NSStringFromClass(type(of: layer)) == "FlutterMetalLayer"
    else { return }
    // Each frame Flutter shows is set as the layer's contents, on the main thread.
    lastShown = lastDrawn
    shownObservation = layer.observe(\.contents) { [weak self] _, _ in
      self?.lastShown = CACurrentMediaTime()
    }
    let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in self?.check() }
    RunLoop.main.add(timer, forMode: .common)
    watchdog = timer
  }

  private func check() {
    let now = CACurrentMediaTime()
    let drawing = now - lastDrawn < 2
    let unshown = now - lastShown
    if drawing && unshown > 3 && !stalled {
      stalled = true
      let layer = viewIfLoaded?.layer
      let size = (layer?.value(forKey: "drawableSize") as? CGSize) ?? .zero
      let scene = (view.window as? CPWindow)?.templateApplicationScene
      Self.log.error(
        """
        The car's map draws but its screen hasn't changed in \(Int(unshown), privacy: .public) s: \
        layer \(String(describing: layer.map { type(of: $0) }), privacy: .public), \
        drawable \(Int(size.width), privacy: .public)x\(Int(size.height), privacy: .public), \
        bounds \(String(describing: layer?.bounds.size), privacy: .public), \
        scale \(layer?.contentsScale ?? -1, privacy: .public), \
        app \(UIApplication.shared.applicationState.rawValue, privacy: .public), \
        scene \(scene?.activationState.rawValue ?? -1, privacy: .public), \
        window \(self.viewIfLoaded?.window != nil, privacy: .public)
        """)
    } else if stalled && unshown < 2 {
      stalled = false
      Self.log.info("The car's map is shown again")
    }
  }

  override func viewDidLayoutSubviews() {
    super.viewDidLayoutSubviews()
    // Laid out before it's in the car's window: nothing to tell yet.
    guard viewIfLoaded?.window != nil else { return }
    guard let scale = flutterScreenIfViewLoaded()?.scale, scale > 0 else {
      // The map would draw nothing: see above.
      Self.log.error("The car's screen has no scale: its map can't be shown")
      return
    }
    let layer = view.layer
    if layer.contentsScale != scale {
      layer.contentsScale = scale
      layer.rasterizationScale = scale
    }
  }
}

/// Maneuver icons for CarPlay, drawn from the app's icon font (`CardinalIcons.ttf`,
/// among Flutter's assets), so the car shows the icons the phone does.
enum ManeuverGlyph {
  /// The side of the square the icon is drawn in, in points: CarPlay scales it to
  /// what each screen shows.
  private static let side: CGFloat = 50

  private static let font: CTFont? = {
    let key = FlutterDartProject.lookupKey(forAsset: "assets/fonts/CardinalIcons.ttf")
    guard let path = Bundle.main.path(forResource: key, ofType: nil),
      let provider = CGDataProvider(url: URL(fileURLWithPath: path) as CFURL),
      let font = CGFont(provider)
    else {
      NSLog("CardinalCarPlay: the icon font wasn't found")
      return nil
    }
    return CTFontCreateWithGraphicsFont(font, side, nil, nil)
  }()

  private static var images: [UInt32: UIImage] = [:]

  /// Each icon's light and dark variants, kept: an image doesn't keep an asset made in
  /// code, and without it the image is only its dark (white) variant.
  private static var assets: [UInt32: UIImageAsset] = [:]

  /// The font's icon at `codePoint`, white on dark and black on light; nil if the font
  /// has none. CarPlay shows a maneuver's icon on the guidance panel, dark or light
  /// as the car is (`guidanceBackgroundColor`), and on banners, the dashboard and
  /// instrument clusters, which can be light: it picks the variant for each. Not a
  /// template image: CarPlay tinted that black, even on the dark panel.
  static func image(codePoint: UInt32) -> UIImage? {
    if let image = images[codePoint] { return image }
    guard let white = glyph(codePoint, color: .white),
      let black = glyph(codePoint, color: .black)
    else { return nil }
    let dark = UITraitCollection(userInterfaceStyle: .dark)
    let asset = UIImageAsset()
    asset.register(black, with: UITraitCollection(userInterfaceStyle: .light))
    asset.register(white, with: dark)
    let image = asset.image(with: dark)
    assets[codePoint] = asset
    images[codePoint] = image
    return image
  }

  private static func glyph(_ codePoint: UInt32, color: UIColor) -> UIImage? {
    guard let font = font, let scalar = Unicode.Scalar(codePoint) else { return nil }
    let characters = Array(String(Character(scalar)).utf16)
    var glyphs = [CGGlyph](repeating: 0, count: characters.count)
    guard CTFontGetGlyphsForCharacters(font, characters, &glyphs, characters.count),
      let path = CTFontCreatePathForGlyph(font, glyphs[0], nil)
    else { return nil }
    let box = path.boundingBoxOfPath
    guard box.width > 0, box.height > 0 else { return nil }
    let size = CGSize(width: side, height: side)
    let scale = min(side / box.width, side / box.height, 1)
    let image = UIGraphicsImageRenderer(size: size).image { context in
      let cg = context.cgContext
      // Glyph outlines have y up; the image has it down.
      cg.translateBy(x: 0, y: side)
      cg.scaleBy(x: 1, y: -1)
      cg.translateBy(
        x: (side - box.width * scale) / 2 - box.minX * scale,
        y: (side - box.height * scale) / 2 - box.minY * scale)
      cg.scaleBy(x: scale, y: scale)
      cg.addPath(path)
      cg.setFillColor(color.cgColor)
      cg.fillPath()
    }
    return image.withRenderingMode(.alwaysOriginal)
  }
}
