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
    // Go mode's question notifications; the rest are passed on to Flutter's plugins.
    GoLiveActivity.shared.becomeNotificationDelegate()
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  /// Navigation's own location updates, kept for as long as the engine is.
  private var navigationFixes: FlutterEventChannel?
  /// Whether those are needed with the screen off, as that changes.
  private var navigationBackground: FlutterMethodChannel?
  private let navigationFixHandler = NavigationFixes()
  /// The voice's audio session, let go off the main thread (see `SpeechSession`).
  private let speechSession = SpeechSession()

  private func register(with engine: FlutterEngine) {
    GeneratedPluginRegistrant.register(with: engine)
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
