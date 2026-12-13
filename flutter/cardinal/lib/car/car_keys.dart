/// The keys of the messages the car's screen is sent (see `car_trip.dart` and
/// `car_destinations.dart`), which the
/// app's car code reads by the same names: `CarPlaySceneDelegate.swift` for CarPlay,
/// `CarTripScreen.kt` for Android Auto.
abstract final class CarKeys {
  static const state = 'state';
  static const mode = 'mode';
  static const route = 'route';
  static const muted = 'muted';
  static const end = 'end';
  static const destination = 'destination';
  static const to = 'to';
  static const status = 'status';
  static const instruction = 'instruction';
  static const step = 'step';
  static const glyph = 'glyph';
  static const maneuver = 'maneuver';
  static const modifier = 'modifier';
  static const drivingSide = 'drivingSide';
  static const toManeuver = 'toManeuver';
  static const toManeuverSeconds = 'toManeuverSeconds';
  static const remaining = 'remaining';
  static const remainingSeconds = 'remainingSeconds';
  static const value = 'value';
  static const unit = 'unit';
  static const at = 'at';
  static const snapped = 'snapped';
  static const index = 'index';
  static const lat = 'lat';
  static const lng = 'lng';
  static const bearing = 'bearing';
  static const speed = 'speed';
  static const id = 'id';
  static const line = 'line';

  /// Of what the car offers to get directions to (`car_destinations.dart`).
  static const cancel = 'cancel';
  static const proceed = 'proceed';
  static const saved = 'saved';
  static const recent = 'recent';
  static const title = 'title';
  static const pinnedTitle = 'pinnedTitle';
  static const recentTitle = 'recentTitle';
  static const places = 'places';
  static const lists = 'lists';
  static const pinned = 'pinned';
  static const name = 'name';
  static const detail = 'detail';

  /// Of the map's own message: where its tiles come from, where it opens, and, added
  /// by the app's car code, the folders its files go in.
  static const tileJson = 'tileJson';
  static const basemap = 'basemap';
  static const view = 'view';

  /// The `User-Agent` its tile server is sent (`user_agent.dart`), and whether asking
  /// it is off (offline mode): the car's engine has no plugins to find either.
  static const userAgent = 'userAgent';
  static const offline = 'offline';
  static const support = 'support';
  static const cache = 'cache';
}
