import Flutter
import UIKit

/// The phone's screen: the app's engine (`AppDelegate.engine`) in a window of its own.
///
/// Not the storyboard's `FlutterViewController`, which would make an engine of its own
/// with the scene: the app's engine may already be running for CarPlay, and outlives
/// this scene. A root `FlutterViewController` made with the engine is how Flutter ties
/// the engine to the scene for plugins' scene events, so it's made before `super`.
class SceneDelegate: FlutterSceneDelegate {
  override func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    if let windowScene = scene as? UIWindowScene {
      let engine = AppDelegate.engine
      // One view per engine: the app has one phone window (`UIApplicationSupportsMultipleScenes`
      // is off), and a scene made while the last one's view is still the engine's gets none.
      if engine.viewController == nil {
        let window = UIWindow(windowScene: windowScene)
        window.rootViewController = FlutterViewController(
          engine: engine, nibName: nil, bundle: nil)
        self.window = window
        window.makeKeyAndVisible()
      }
    }
    super.scene(scene, willConnectTo: session, options: connectionOptions)
  }
}
