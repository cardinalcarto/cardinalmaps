import AVFoundation
import Flutter
import os

/// The audio session navigation's voice speaks in, held and let go as Dart says
/// (`IosSpeechFocus` in `speech.dart`, on `cardinal/navigation/speech`), off the main
/// thread.
///
/// Letting go of it, which lets other apps' audio turned down under the voice come back
/// up (`notifyOthersOnDeactivation`), takes a good half second: on the main thread, as
/// `flutter_tts` did it, both of the app's screens stopped for it. Here it's done on a
/// queue of its own, in the order asked, so a hold right after a let-go is never undone
/// by it; a let-go still waiting there when a hold is asked for is dropped, as the voice
/// is about to speak and would be cut off by it. A let-go while the voice is speaking
/// fails, as iOS won't take the session from audio that's playing (busy): as when the
/// voice was cut off and is still winding down. It's tried once more a moment later,
/// unless the session was asked for anything since, so other apps' audio isn't left
/// turned down.
final class SpeechSession {
  private static let log = Logger(subsystem: "com.cardinalcarto.cardinal", category: "Speech")
  private let queue = DispatchQueue(label: "com.cardinalcarto.cardinal.speech-session")
  private var channel: FlutterMethodChannel?

  /// How many times the session was asked to be held or let go, counted as it's asked
  /// (on the main thread) and read on `queue`: a let-go is tried, and tried again, only
  /// while it's the last asked.
  private var asked = 0
  private let askedLock = NSLock()

  private var lastAsked: Int {
    askedLock.lock()
    defer { askedLock.unlock() }
    return asked
  }

  func attach(messenger: FlutterBinaryMessenger) {
    let channel = FlutterMethodChannel(
      name: "cardinal/navigation/speech", binaryMessenger: messenger)
    channel.setMethodCallHandler { [weak self] call, result in
      guard let self else { return result(nil) }
      switch call.method {
      case "activate": self.set(active: true)
      case "deactivate": self.set(active: false)
      default: return result(FlutterMethodNotImplemented)
      }
      result(nil)
    }
    self.channel = channel
  }

  private func set(active: Bool) {
    askedLock.lock()
    asked += 1
    let now = asked
    askedLock.unlock()
    queue.async { self.apply(active: active, asked: now, again: !active) }
  }

  private func apply(active: Bool, asked: Int, again: Bool) {
    // A let-go a hold has overtaken: the session stays held for the voice.
    if !active && lastAsked != asked { return }
    do {
      try AVAudioSession.sharedInstance().setActive(
        active, options: active ? [] : .notifyOthersOnDeactivation)
    } catch {
      let busy = (error as NSError).code == AVAudioSession.ErrorCode.isBusy.rawValue
      if again && busy {
        queue.asyncAfter(deadline: .now() + 0.5) {
          self.apply(active: false, asked: asked, again: false)
        }
        return
      }
      Self.log.error(
        "Couldn't \(active ? "activate" : "deactivate", privacy: .public) the speech session: \(error.localizedDescription, privacy: .public)"
      )
    }
  }
}
