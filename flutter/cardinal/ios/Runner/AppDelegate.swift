import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate {
  /// The app's engine, which runs `main`.
  ///
  /// It's the app's, not the phone scene's, as `AppEngine.kt` is on Android: CarPlay can
  /// launch the app with no phone scene, or keep it running after the phone scene is
  /// gone, and the car's screen takes its map and trip from this engine
  /// (`CarPlayBridge`). So it starts with whichever comes first, the phone's scene
  /// (`SceneDelegate`) or the car's (`CarPlaySceneDelegate`), and lasts as long as the
  /// app. The phone's scene shows it in its own `FlutterViewController`.
  static var engine: FlutterEngine {
    (UIApplication.shared.delegate as! AppDelegate).engine
  }

  private lazy var engine: FlutterEngine = {
    let engine = FlutterEngine(name: "cardinal")
    engine.run()
    register(with: engine)
    return engine
  }()

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    NavLog.shared.observeApplication()
    navigationFixHandler.onUpdate = { NavLog.shared.receivedLocation() }
    // Go mode's question notifications; the rest are passed on to Flutter's plugins.
    GoLiveActivity.shared.becomeNotificationDelegate()
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  private var transparency: FlutterEventChannel?

  /// Navigation's own location updates, kept for as long as the engine is.
  private var navigationFixes: FlutterEventChannel?
  /// Whether those are needed with the screen off, as that changes.
  private var navigationBackground: FlutterMethodChannel?
  private let navigationFixHandler = NavigationFixes()
  /// The voice's audio session, let go off the main thread (see `SpeechSession`).
  private let speechSession = SpeechSession()
  /// The voice from on-device synthesis, and recording a voice for it (see `PcmPlayer`
  /// and `VoiceRecorder`).
  private let pcmPlayer = PcmPlayer()
  private lazy var voiceRecorder = VoiceRecorder(player: pcmPlayer)
  private let voiceFilePicker = VoiceFilePicker()

  private func register(with engine: FlutterEngine) {
    GeneratedPluginRegistrant.register(with: engine)
    // The installation identity and MLS ratchets cannot be cloned onto
    // another device. Mark the parent directories so atomically replacing
    // individual state files does not reset their backup policy.
    let sharing = FlutterMethodChannel(
      name: "cardinal/sharing", binaryMessenger: engine.binaryMessenger)
    sharing.setMethodCallHandler { call, result in
      guard call.method == "directory", let name = call.arguments as? String,
        name == "voice-sharing" || name == "shared-maps"
      else {
        result(FlutterMethodNotImplemented)
        return
      }
      do {
        let files = FileManager.default
        let support = try files.url(
          for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        var folder = support.appendingPathComponent(name, isDirectory: true)
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try folder.setResourceValues(values)
        result(folder.path)
      } catch {
        result(FlutterError(code: "storage", message: "Sharing storage unavailable", details: nil))
      }
    }
    let transparency = FlutterEventChannel(
      name: "cardinal/display/reduceTransparency", binaryMessenger: engine.binaryMessenger)
    transparency.setStreamHandler(ReduceTransparency())
    self.transparency = transparency
    // The Duo's safe area excludes a whole column for the status bar. Report
    // the actual occlusions so Flutter can use the space below it.
    let display = FlutterMethodChannel(
      name: "cardinal/display", binaryMessenger: engine.binaryMessenger)
    display.setMethodCallHandler { [weak engine] call, result in
      guard call.method == "occlusions" else {
        result(FlutterMethodNotImplemented)
        return
      }
      if #available(iOS 27.1, *), let view = engine?.viewController?.viewIfLoaded {
        result(view.reservedRegions(kind: .occlusion).map { region in
          let frame = region.frame
          return [frame.minX, frame.minY, frame.maxX, frame.maxY].map { Double($0) }
        })
      } else {
        result(nil)
      }
    }
    if let registrar = engine.registrar(forPlugin: "CardinalNavigation") {
      let channel = FlutterEventChannel(
        name: "cardinal/navigation/fixes", binaryMessenger: registrar.messenger())
      channel.setStreamHandler(navigationFixHandler)
      navigationFixes = channel
      let background = FlutterMethodChannel(
        name: "cardinal/navigation/background", binaryMessenger: registrar.messenger())
      let fixes = navigationFixHandler
      background.setMethodCallHandler { call, result in
        guard call.method == "setBackground", let needed = call.arguments as? Bool else {
          result(FlutterMethodNotImplemented)
          return
        }
        fixes.setBackground(needed)
        result(nil)
      }
      navigationBackground = background
      speechSession.attach(messenger: registrar.messenger())
      pcmPlayer.attach(messenger: registrar.messenger())
      voiceRecorder.attach(messenger: registrar.messenger())
      voiceFilePicker.attach(messenger: registrar.messenger(), engine: engine)
      // A car's screen is told of the trip from this engine (see `CarPlayBridge`).
      CarPlayBridge.shared.attachPhone(messenger: registrar.messenger())
    }
    // Directions and places other apps ask for (see `MapRequests`).
    if let registrar = engine.registrar(forPlugin: "CardinalMapRequests") {
      MapRequests.shared.attach(registrar: registrar)
    }
    // Go mode's Live Activity (see `GoLiveActivity`).
    if let registrar = engine.registrar(forPlugin: "CardinalGoActivity") {
      GoLiveActivity.shared.attach(messenger: registrar.messenger())
    }
  }
}

/// Flutter exposes Increase Contrast but iOS allows Reduce Transparency independently.
private final class ReduceTransparency: NSObject, FlutterStreamHandler {
  private var observer: NSObjectProtocol?

  func onListen(withArguments arguments: Any?, eventSink events: @escaping FlutterEventSink)
    -> FlutterError?
  {
    _ = onCancel(withArguments: nil)
    observer = NotificationCenter.default.addObserver(
      forName: UIAccessibility.reduceTransparencyStatusDidChangeNotification,
      object: nil, queue: .main
    ) { _ in
      events(UIAccessibility.isReduceTransparencyEnabled)
    }
    events(UIAccessibility.isReduceTransparencyEnabled)
    return nil
  }

  func onCancel(withArguments arguments: Any?) -> FlutterError? {
    if let observer {
      NotificationCenter.default.removeObserver(observer)
      self.observer = nil
    }
    return nil
  }
}
