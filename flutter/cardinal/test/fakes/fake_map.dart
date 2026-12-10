import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

/// A map controller without a map, for widget tests (the map needs Flutter GPU): it
/// records the subject and GeoJSON it's given, and where it's flown.
class FakeMap extends SparkleMapController {
  /// Whether a subject is being kept in view; tests clear it to stand for the map being
  /// moved by hand.
  bool subject = false;
  int subjectsSet = 0;
  double? subjectMaxZoom;
  final geoJson = <String, Object>{};

  @override
  bool get hasSubject => subject;

  @override
  void setSubject({
    required double west,
    required double south,
    required double east,
    required double north,
    required double maxZoom,
    double margin = 0,
    EdgeInsets clear = EdgeInsets.zero,
    double? bearing,
    double? pitch,
  }) {
    subject = true;
    subjectsSet++;
    subjectMargin = margin;
    subjectClear = clear;
    // As the map's: showing a subject ends following.
    _following.value = false;
    subjectMaxZoom = maxZoom;
    subjectBearing = bearing;
    subjectPitch = pitch;
    subjectAngles.add((bearing: bearing, pitch: pitch));
    subjectBounds = (west: west, south: south, east: east, north: north);
  }

  /// The bearing and pitch the last subject was set to show at, null for the camera's.
  double? subjectBearing;
  double? subjectPitch;

  /// The bearing and pitch of each subject set, in order.
  final subjectAngles = <({double? bearing, double? pitch})>[];

  /// The margin, and what was to be kept clear, of the last subject set.
  double? subjectMargin;
  EdgeInsets? subjectClear;

  /// The bounds of the last subject set.
  ({double west, double south, double east, double north})? subjectBounds;

  @override
  void clearSubject() => subject = false;

  @override
  void setPadding(EdgeInsets padding) {}

  @override
  void setGeoJson(String source, Object geojson) {
    calls.add(source);
    geoJson[source] = geojson;
    written.add((source: source, geojson: geojson));
  }

  /// Each [setGeoJson], in order: what's drawn between, not only what's drawn last.
  final written = <({String source, Object geojson})>[];

  /// The images [addImages] was given, in order.
  final images = <SpriteImageInput>[];

  /// What's happened in order: `images` for [addImages], the source for [setGeoJson].
  final calls = <String>[];

  @override
  void addImages(List<SpriteImageInput> images) {
    calls.add('images');
    this.images.addAll(images);
  }

  /// Without a map to draw, as if it had drawn everything at once.
  @override
  Future<void> get firstComplete async {}

  /// The ground under the screen, if the test wants any: screen pixels as hundredths of
  /// a degree, from the origin.
  bool hasGround = false;

  @override
  ({double lng, double lat})? screenToLngLat(Offset position) =>
      hasGround ? (lng: position.dx / 100, lat: position.dy / 100) : null;

  /// Where [flyTo] last sent the camera.
  ({double lng, double lat, double zoom})? flownTo;

  @override
  void flyTo({
    required double lng,
    required double lat,
    required double zoom,
  }) => flownTo = (lng: lng, lat: lat, zoom: zoom);

  /// Where the camera is, if the test says: [easeTo] moves it there at once.
  CameraState? cameraState;

  @override
  CameraState? get camera => cameraState;

  /// Where [easeTo] was asked to take the camera, in order.
  final eases = <({double lng, double lat, double zoom})>[];

  @override
  void easeTo({
    required double lng,
    required double lat,
    required double zoom,
    double? bearing,
    double? pitch,
    Duration duration = const Duration(milliseconds: 500),
    EaseCurve curve = EaseCurve.ease,
  }) {
    eases.add((lng: lng, lat: lat, zoom: zoom));
    subject = false;
    final was = cameraState;
    if (was != null) {
      cameraState = CameraState(
        lng: lng,
        lat: lat,
        zoom: zoom,
        bearing: bearing ?? was.bearing,
        pitch: pitch ?? was.pitch,
      );
    }
  }

  /// Where [setPuck] put the puck, in order, with how long each glide took.
  final pucks =
      <({double lng, double lat, double bearing, Duration duration})>[];
  bool puckVisible = false;
  PuckStyle? puckStyle;

  @override
  void setPuck({
    required double lng,
    required double lat,
    required double bearing,
    Duration duration = Duration.zero,
  }) => pucks.add((lng: lng, lat: lat, bearing: bearing, duration: duration));

  @override
  void setPuckVisible(bool visible) => puckVisible = visible;

  @override
  void setPuckStyle(PuckStyle style) => puckStyle = style;

  /// What [follow] was told, in order.
  final follows = <({double zoom, double pitch, EdgeInsets padding})>[];

  @override
  void follow({
    required double zoom,
    double pitch = 0,
    double? bearing,
    EdgeInsets padding = EdgeInsets.zero,
    Duration duration = const Duration(milliseconds: 600),
  }) {
    follows.add((zoom: zoom, pitch: pitch, padding: padding));
    _following.value = true;
  }

  @override
  void stopFollowing() => _following.value = false;

  /// The style's credits: none, unless the test gives some.
  @override
  final ValueNotifier<List<String>> attributions = ValueNotifier(const []);

  /// Tests set it false to stand for the map being moved by hand.
  @override
  ValueNotifier<bool> get following => _following;
  final _following = ValueNotifier(false);
}
