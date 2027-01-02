/// Trips started from a car's screen: directions to a saved or recent place, from where
/// you are, navigated as a trip started on the phone is.
library;

import 'dart:async';

import 'package:collection/collection.dart';
import 'package:flutter/foundation.dart';

import '../directions/map_requests.dart' show MapRequest, RequestedPlace;
import '../directions/route_source.dart';
import '../geocoder/address.dart';
import '../l10n/app_localizations.dart';
import '../map/location.dart' show LocationSource, locationAllowed;
import '../navigation/navigation_controller.dart';
import '../navigation/navigation_location.dart';
import '../saved/saved_names.dart';
import '../store/store.dart';
import 'car_keys.dart';

/// The most places of each kind the car is sent, and the most rows of a list of saved
/// places. The car's system shows fewer than this, as many as it allows (fewer while
/// driving); this only bounds the message for someone with a great many saved.
const carPlacesMost = 50;

/// How many levels of lists the car shows under the saved places' row; what's deeper
/// is shown in the deepest, opened. CarPlay allows five templates on its stack: the
/// map, Destinations, the saved places, and two levels of lists. Android Auto allows
/// as many screens, and has fewer under them.
const carSavedDepth = 2;

/// Budget per loading step, including getting a current position.
const carLocationWait = Duration(seconds: 9);

typedef CarSearch = Future<List<Place>> Function(
  String query,
  LngLat focus,
  Future<void> abort,
);
typedef CarChoice = Future<int?> Function(List<Place> places, bool replacing);

/// A list of saved places as the car shows it: the pinned places (at the top only),
/// then the lists in it, then its places.
class CarSavedList {
  const CarSavedList(
    this.list, {
    this.pinned = const [],
    required this.lists,
    required this.places,
  });

  /// The list in Saved; null for the top level.
  final SavedList? list;
  final List<SavedPlace> pinned;
  final List<CarSavedList> lists;
  final List<SavedPlace> places;
}

/// The saved places the car offers, in lists as Saved has them ([carSavedDepth] levels
/// deep), in Saved's order: at the top the pinned ones first, then the lists, then the
/// places in none that aren't pinned. Each place shows once in a list, by its first copy
/// there; a list with no places in it, at any level, isn't shown.
CarSavedList carSavedPlaces(SavedTree tree) {
  List<SavedPlace> once(Iterable<SavedPlace> copies) {
    final seen = <String>{};
    return [
      for (final copy in copies)
        if (seen.add(copy.id)) copy,
    ];
  }

  CarSavedList? folder(SavedList list, int depth) {
    // Everything under the deepest level shows in it, as Saved's order opens it.
    final List<CarSavedList> lists;
    final List<SavedPlace> places;
    if (depth >= carSavedDepth) {
      lists = const [];
      places = once(_opened(tree, list.id));
    } else {
      lists = _folders(tree, list.id, depth + 1, folder);
      places = once(tree.placesIn(list.id));
    }
    if (lists.isEmpty && places.isEmpty) return null;
    return _bounded(list, lists, places);
  }

  final pinned = once(tree.pinned);
  final pinnedIds = {for (final copy in pinned) copy.id};
  return _bounded(
    null,
    _folders(tree, null, 1, folder),
    once(tree.placesIn(null).where((copy) => !pinnedIds.contains(copy.id))),
    pinned: pinned,
  );
}

List<CarSavedList> _folders(
  SavedTree tree,
  int? parent,
  int depth,
  CarSavedList? Function(SavedList list, int depth) folder,
) => [for (final list in tree.listsIn(parent)) ?folder(list, depth)];

/// Every copy in the list [id], every level opened, in Saved's order: as
/// [SavedTree.inOrder] for one list.
List<SavedPlace> _opened(SavedTree tree, int id) => [
  for (final list in tree.listsIn(id)) ..._opened(tree, list.id),
  ...tree.placesIn(id),
];

/// A list of no more than [carPlacesMost] rows, in the order the car shows them: the
/// pinned places, the lists, the places.
CarSavedList _bounded(
  SavedList? list,
  List<CarSavedList> lists,
  List<SavedPlace> places, {
  List<SavedPlace> pinned = const [],
}) {
  final first = pinned.take(carPlacesMost).toList();
  final shown = lists.take(carPlacesMost - first.length).toList();
  return CarSavedList(
    list,
    pinned: first,
    lists: shown,
    places: places.take(carPlacesMost - first.length - shown.length).toList(),
  );
}

/// What the car offers to get directions to, with no trip under way, and what it does
/// when one is chosen.
///
/// While [start]ed it sends, through [send]:
///
/// - `places`, now and whenever Saved or the recent searches change: what the car's
///   Destinations panel shows, under its `title`: the saved places
///   ([carSavedPlaces]), under the title of the row that opens them (`saved`:
///   `{title, pinned, lists, places}`, shown in that order), each list in it `{id,
///   name, lists, places}`, and the recent searches, newest first (`recent`). Each
///   place has an ID, its name and a line under it; a saved place's ID is of where it's
///   shown, as the same copy can be both pinned and in a list.
/// - `directions`, when a place chosen ([go]) couldn't be got to, with the status the
///   trip screen shows for why (`{status}`), and null once that's no longer so: when
///   another place is chosen, or a trip starts.
///
/// A place chosen gets driving directions from where you are, as the phone's directions
/// do (the device's location, never asking for permission: a car can't), and its best
/// route is navigated ([NavigationController.start]), which the car shows as any trip.
/// Without your location it says why as a trip does once it's lost it; without a route,
/// as a trip does when it can't find a new one.
class CarDestinations {
  CarDestinations({
    required this.controller,
    required this.saved,
    required this.recents,
    required this.routes,
    required this.location,
    required this._words,
    this.search,
    this.onTripStarted,
  });

  final NavigationController controller;
  final SavedStore saved;
  final RecentSearchStore recents;
  final RouteSource routes;
  final LocationSource location;
  final AppLocalizations Function() _words;
  final CarSearch? search;
  final VoidCallback? onTripStarted;

  void Function(String method, Object? arguments)? _send;
  StreamSubscription<SavedTree>? _watchSaved;
  StreamSubscription<List<Place>>? _watchRecents;
  CarSavedList _saved = const CarSavedList(null, lists: [], places: []);
  List<Place> _recents = const [];

  /// Points to offer by ID, with their saved or recent display names.
  Map<String, RequestedPlace> _offered = const {};

  /// Completes to give up the directions being found.
  Completer<void>? _finding;
  bool _problem = false;

  static const _same = DeepCollectionEquality();
  Map<String, Object?>? _sentPlaces;

  /// Starts sending what the car offers, through [send].
  void start(void Function(String method, Object? arguments) send) {
    stop();
    _send = send;
    _sentPlaces = null;
    controller.addListener(_tripChanged);
    _watchSaved = saved.watch().listen((tree) {
      _saved = carSavedPlaces(tree);
      _sendPlaces();
    });
    _watchRecents = recents.watch().listen((places) {
      _recents = places.take(carPlacesMost).toList();
      _sendPlaces();
    });
  }

  /// Stops, as the car goes: directions being found are given up.
  void stop() {
    if (_send == null) return;
    _send = null;
    controller.removeListener(_tripChanged);
    unawaited(_watchSaved?.cancel());
    unawaited(_watchRecents?.cancel());
    _watchSaved = null;
    _watchRecents = null;
    cancel();
    _problem = false;
    _offered = const {};
  }

  void _sendPlaces() {
    final send = _send;
    if (send == null) return;
    final words = _words();
    final offered = <String, RequestedPlace>{};
    Map<String, Object?> row(
      String id,
      String name,
      String? detail,
      LngLat at,
    ) {
      offered[id] = RequestedPlace.point(at, name: name);
      return {
        CarKeys.id: id,
        CarKeys.name: name,
        if (detail != null && detail.isNotEmpty) CarKeys.detail: detail,
      };
    }

    // Each copy under its own ID: a place in two lists may have a name in each.
    Map<String, Object?> savedRow(String where, SavedPlace copy) => row(
      'saved/$where/${copy.entryId}',
      savedName(copy),
      savedSubtitle(copy),
      copy.place.center,
    );
    Map<String, Object?> savedList(CarSavedList shown) => {
      if (shown.list == null)
        CarKeys.pinned: [
          for (final copy in shown.pinned) savedRow('pinned', copy),
        ],
      CarKeys.places: [
        for (final copy in shown.places)
          savedRow('${shown.list?.id ?? 'top'}', copy),
      ],
      CarKeys.lists: [
        for (final child in shown.lists)
          {
            CarKeys.id: 'list/${child.list!.id}',
            CarKeys.name: child.list!.name,
            ...savedList(child),
          },
      ],
    };

    final places = {
      CarKeys.title: words.carDestinations,
      CarKeys.recent: [
        for (final place in _recents)
          row(
            'recent/${place.id}',
            placeTitle(place),
            placeSubtitle(place),
            place.center,
          ),
      ],
      CarKeys.saved: {
        CarKeys.title: words.carSavedPlaces,
        ...savedList(_saved),
      },
    };
    _offered = offered;
    if (_same.equals(places, _sentPlaces)) return;
    _sentPlaces = places;
    send('places', places);
  }

  void _tripChanged() {
    if (controller.state != NavigationState.idle) _setProblem(null);
  }

  void _setProblem(String? status) {
    final send = _send;
    if (send == null || (status == null && !_problem)) return;
    _problem = status != null;
    send('directions', status == null ? null : {CarKeys.status: status});
  }

  /// Gets directions to the place sent under [id], and navigates them. Does nothing
  /// while a trip is under way or directions are being found: the car shows the trip,
  /// or the directions being found end. A place that isn't offered, as one sent before
  /// the places changed, can't be got to, and the car is told so: it shows its loading
  /// indicator until it's told something.
  Future<void> go(
    Object? id, {
    Future<bool?> Function()? confirmLongTrip,
  }) async {
    if (_finding != null || controller.state != NavigationState.idle) return;
    final place = _offered[id];
    if (place == null) {
      _setProblem(_words().carDirectionsFailed);
      return;
    }
    await _find(place, confirmLongTrip: confirmLongTrip);
  }

  /// A new Assistant or POI request supersedes any pending lookup. Keep
  /// guidance running until a replacement is chosen and routable.
  Future<void> navigate(
    Object? uri, {
    required CarChoice choose,
    required Future<bool?> Function() confirmLongTrip,
  }) async {
    if (_send == null) return;
    cancel();
    final request = MapRequest.fromAndroidNavigation(uri);
    final to = request?.to;
    if (to == null || request?.mode != TravelMode.driving) {
      _setProblem(_words().carUnsupportedDirections);
      return;
    }
    _send?.call('finding', _words().carFindingRoute);
    await _find(to, choose: choose, confirmLongTrip: confirmLongTrip);
  }

  /// End in the car, loss of navigation focus, or a disconnected session
  /// also cancels a search or route that hasn't reached Start yet.
  void cancel() {
    _finding?.complete();
    _finding = null;
  }

  Future<void> _find(
    RequestedPlace requested, {
    CarChoice? choose,
    Future<bool?> Function()? confirmLongTrip,
  }) async {
    final finding = _finding = Completer<void>();
    final trip = controller.tripId;
    bool current() => identical(_finding, finding) && trip == controller.tripId;
    // One budget per loading step. Time spent choosing isn't a network wait.
    final watch = Stopwatch()..start();
    Duration remaining() => carLocationWait - watch.elapsed;
    final words = _words();
    Future<LngLat?> here() async {
      final (:at, :problem) = await _whereYouAre().timeout(remaining());
      if (!current()) return null;
      if (at == null) {
        _setProblem(_locationWords(problem ?? LocationProblem.failed, words));
      }
      return at;
    }

    _setProblem(null);
    try {
      var at = await here();
      if (at == null || !current()) return;
      final replacing = controller.state != NavigationState.idle;
      final point = requested.point;
      final matches = point != null
          ? [pointPlace(point, name: requested.name)]
          : await search
                ?.call(requested.query!, at, finding.future)
                .timeout(remaining());
      if (!current()) return;
      if (matches == null || matches.isEmpty) {
        _setProblem(words.carDestinationNotFound);
        return;
      }
      // A coordinate is unambiguous. For text, let the driver see which
      // place matched, even if there was just one result.
      var place = matches.first;
      if (point == null || replacing) {
        final answer = await choose?.call(matches, replacing);
        if (!current() ||
            answer == null ||
            answer < 0 ||
            answer >= matches.length) {
          return;
        }
        place = matches[answer];
        watch.reset();
        _send?.call('finding', words.carFindingRoute);
        // The driver may have travelled while the list was open.
        at = await here();
        if (at == null || !current()) return;
      }
      if (isLongTrip(at, place.center)) {
        final proceed = await confirmLongTrip?.call();
        if (!current() || proceed != true) return;
        watch.reset();
        at = await here();
        if (at == null || !current()) return;
      }
      final found = await routes
          .routes(
            mode: TravelMode.driving,
            wheelchair: false,
            from: at,
            to: place.center,
            abort: finding.future,
          )
          .timeout(remaining());
      if (!current()) return;
      final route = found.firstOrNull;
      if (route == null) {
        _setProblem(words.navigationRerouteNoRoute);
        return;
      }
      if (controller.state != NavigationState.idle) {
        // End resets the trip synchronously. Take up the new trip before
        // SharedFixes releases the background hold at the next microtask.
        unawaited(controller.end());
      }
      controller.start(
        route: route,
        mode: TravelMode.driving,
        wheelchair: false,
        destinationName: placeTitle(place),
      );
      onTripStarted?.call();
    } on Object catch (e) {
      if (!current()) return;
      debugPrint('car: directions failed (${e.runtimeType})');
      _setProblem(_failureWords(RerouteFailure.of(e), words));
    } finally {
      if (identical(_finding, finding)) cancel();
    }
  }

  /// Where you are, as the phone's directions start from it; or why that can't be had.
  Future<({LngLat? at, LocationProblem? problem})> _whereYouAre() async {
    try {
      if (!locationAllowed(await location.checkPermission()) ||
          (!controller.autoDriveEnabled &&
              !await location.hasPrecisePermission())) {
        return (at: null, problem: LocationProblem.denied);
      }
      if (!await location.serviceEnabled()) {
        return (at: null, problem: LocationProblem.off);
      }
      // Bounded: while it's waited for, the car's spinner shows and no other place can
      // be chosen there.
      final fix = await location.current(recentOnly: true);
      return fix == null
          ? (at: null, problem: LocationProblem.failed)
          : (at: LngLat(fix.lng, fix.lat), problem: null);
    } on Object catch (e) {
      debugPrint('car: location: $e');
      return (at: null, problem: LocationProblem.failed);
    }
  }

  static String _locationWords(
    LocationProblem problem,
    AppLocalizations words,
  ) => switch (problem) {
    LocationProblem.off => words.carEnableLocation,
    LocationProblem.denied => words.carAllowLocation,
    LocationProblem.failed => words.navigationLocationFailed,
  };

  /// What the trip screen says when a new route can't be found for [failure], but for
  /// the catch-all, which there says a *new* route.
  static String _failureWords(RerouteFailure failure, AppLocalizations words) =>
      switch (failure) {
        RerouteFailure.noRoute => words.navigationRerouteNoRoute,
        RerouteFailure.outsideOfflineArea => words.navigationRerouteOutsideArea,
        RerouteFailure.noOfflineArea => words.navigationRerouteNoOfflineArea,
        RerouteFailure.failed => words.carDirectionsFailed,
      };
}
