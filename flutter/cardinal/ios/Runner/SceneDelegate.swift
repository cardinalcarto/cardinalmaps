import Flutter
import UIKit
import os

/// The phone's screen: the app's engine (`AppDelegate.engine`) in a window of its own.
///
/// Not the storyboard's `FlutterViewController`, which would make an engine of its own
/// with the scene: the app's engine may already be running for CarPlay, and outlives
/// this scene. A root `FlutterViewController` made with the engine is how Flutter ties
/// the engine to the scene for plugins' scene events, so it's made before `super`.
class SceneDelegate: FlutterSceneDelegate {
  private static let log = Logger(subsystem: "com.cardinalcarto.cardinal", category: "Scene")

  override func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    if let windowScene = scene as? UIWindowScene {
      let engine = AppDelegate.engine
      // The app has one phone window (`UIApplicationSupportsMultipleScenes` is off), so
      // a view the engine still has is of one gone, not yet let go of: this one takes
      // the engine, rather than opening blank.
      if let gone = engine.viewController {
        Self.log.notice("The phone's window takes the engine from one that's gone")
        engine.viewController = nil
        // Let go of the old view too: alive, it would still follow the app's comings
        // and goings, and make and drop the engine's surface for a view not shown
        // (`surfaceUpdated:` isn't kept to the engine's own view).
        gone.viewIfLoaded?.window?.rootViewController = nil
      }
      let window = UIWindow(windowScene: windowScene)
      window.rootViewController = FlutterViewController(
        engine: engine, nibName: nil, bundle: nil)
      self.window = window
      window.makeKeyAndVisible()
    }
    super.scene(scene, willConnectTo: session, options: connectionOptions)
  }
}
