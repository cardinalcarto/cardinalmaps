import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:geolocator/geolocator.dart' show Geolocator;
import 'package:http/http.dart' as http;

import '../geocoder/geocoder.dart';
import '../offline/offline_mode.dart';
import '../store/store.dart';

const _visibleLimit = 10;

bool _contains(Viewport view, LngLat point) {
  if (point.lat < view.south || point.lat > view.north) return false;
  return view.west <= view.east
      ? point.lon >= view.west && point.lon <= view.east
      : point.lon >= view.west || point.lon <= view.east;
}

// Move branches only between slots already won by the same POI name.
// Never sort the whole list by distance. A city, address or better text
// match should keep its rank. Leave a deliberately panned map alone.
List<Place> _nearbyBranches(
  List<Place> candidates,
  String text,
  LngLat? here,
  Viewport? view,
) {
  if (here == null || (view != null && !_contains(view, here))) {
    return candidates.take(_visibleLimit).toList();
  }
  String key(String name) => name.trim().toLowerCase().replaceAll('’', "'");
  final query = key(text);
  final slots = <String, List<int>>{};
  for (final (i, place) in candidates.indexed) {
    if (place.kind != 'poi' ||
        place.name == null ||
        place.matchedAddress != null) {
      continue;
    }
    final name = key(place.name!);
    // In particular, leave address and area-qualified searches in order.
    if (!name.startsWith(query)) continue;
    (slots[name] ??= []).add(i);
  }

  final ranked = candidates.toList();
  for (final indices in slots.values) {
    if (indices.length < 2 || indices.first >= _visibleLimit) continue;
    final distances =
        [
          for (final i in indices)
            (
              index: i,
              meters: Geolocator.distanceBetween(
                here.lat,
                here.lon,
                candidates[i].center.lat,
                candidates[i].center.lon,
              ),
            ),
        ]..sort((a, b) {
          final byDistance = a.meters.compareTo(b.meters);
          return byDistance != 0 ? byDistance : a.index.compareTo(b.index);
        });
    for (final (i, slot) in indices.indexed) {
      ranked[slot] = candidates[distances[i].index];
    }
  }
  return ranked.take(_visibleLimit).toList();
}

/// Search as you type: results for the latest text, fetched once typing pauses.
///
/// Requests in flight keep going when the text changes, so results can be a few
/// characters behind while typing; an answer never replaces a newer one's.
///
/// Search goes to [online], or to [offline] while [offlineMode] is on (and before it's
/// known, and always without one); when that changes, the text is searched again where
/// it now goes.
///
/// In offline mode, when [offline] finds nothing, [offersOnline] says the results should
/// ask whether to search online, and [searchOnlineOnce] does: that text, once, and the
/// next text goes to the device again. With offline mode off it's never offered.
class PlaceSearch extends ChangeNotifier {
  PlaceSearch({
    required this.offline,
    required this.online,
    this.offlineMode,
    this.lang,
    this.debounce = const Duration(milliseconds: 300),
  }) {
    _online = offlineMode?.value == false;
    offlineMode?.addListener(_modeChanged);
  }

  /// Offline mode, which says where search goes.
  final OfflineMode? offlineMode;

  void _modeChanged() {
    final online = offlineMode?.value == false;
    if (online == _online) return;
    _online = online;
    _searchAgain();
  }

  /// Whether [results] came from [online].
  bool get resultsOnline => _resultsOnline;
  bool _resultsOnline = false;

  /// Whether to ask if [text] should be searched online: search is on the device, it
  /// found nothing for it, and it hasn't been searched online already.
  bool get offersOnline =>
      !_online &&
      !_loading &&
      _error == null &&
      !_resultsOnline &&
      _results.isEmpty &&
      _text.trim().isNotEmpty;

  /// Searches [text] online, now, once: the next text goes where search goes.
  void searchOnlineOnce() {
    if (_text.trim().isEmpty) return;
    _timer?.cancel();
    _loading = true;
    notifyListeners();
    unawaited(_search(_text, forceOnline: true));
  }

  final Geocoder offline;
  final Geocoder online;

  /// Whether search goes [online]: offline mode is known to be off.
  bool get searchesOnline => _online;
  bool _online = false;

  /// The language of queries and results, as a BCP 47 tag.
  final String? lang;
  final Duration debounce;

  /// The map center or the endpoint being searched from in Directions.
  LngLat? focus;

  /// What the map shows, which says how much nearness counts.
  Viewport? viewport;

  /// A recent fix biases search alongside the visible map.
  LngLat? get userLocation => _userLocation;
  LngLat? _userLocation;
  set userLocation(LngLat? value) {
    if (_userLocation == value) return;
    _userLocation = value;
    // A fix may arrive after the first response. Reuse that response
    // without sending another query or changing its quantized focus.
    if (_onlineCandidates case final candidates?) {
      _results = _nearbyBranches(
        candidates.places,
        candidates.text,
        value,
        candidates.viewport,
      );
      notifyListeners();
    }
  }

  ({List<Place> places, String text, Viewport? viewport})? _onlineCandidates;

  /// The text the results are for, or will be once they arrive.
  String get text => _text;
  String _text = '';

  /// Results for [text], most relevant first. Kept from the previous text while new ones
  /// load, so the list doesn't flash empty.
  List<Place> get results => _results;
  List<Place> _results = const [];

  /// Whether results for [text] are still to come.
  bool get loading => _loading;
  bool _loading = false;

  /// Why the last search failed, if it did.
  Object? get error => _error;
  Object? _error;

  Timer? _timer;

  /// How many requests have been sent; each is numbered by the count when it was sent.
  int _sent = 0;

  /// The number of the newest request whose answer is showing (or that clearing the
  /// text overtook): answers to older ones are dropped.
  int _shown = 0;

  /// Completes when this is disposed, cancelling whatever is in flight.
  final _closed = Completer<void>();

  /// The text changed.
  void update(String text) {
    if (text == _text) return;
    _text = text;
    _timer?.cancel();
    if (text.trim().isEmpty) {
      // Answers still on their way are for text that's gone.
      _shown = _sent;
      _results = const [];
      _onlineCandidates = null;
      _resultsOnline = false;
      _loading = false;
      _error = null;
    } else {
      _loading = true;
      _timer = Timer(debounce, () => _search(text));
    }
    notifyListeners();
  }

  /// Searches the text again, if there is any, as if it had just been typed.
  void _searchAgain() {
    if (_text.trim().isEmpty) return;
    _timer?.cancel();
    _loading = true;
    _timer = Timer(debounce, () => _search(_text));
    notifyListeners();
  }

  /// Search for [text], leaving earlier requests running: for a fast typist, their
  /// answers are the only ones that arrive while typing, a few characters behind.
  ///
  /// [forceOnline] searches online whatever offline mode says.
  Future<void> _search(String text, {bool forceOnline = false}) async {
    final number = ++_sent;
    List<Place>? results;
    Object? error;
    final fromOnline = _online || forceOnline;
    final view = viewport;
    Future<List<Place>> find(Geocoder geocoder) => geocoder.search(
      text,
      focus: userLocation ?? (viewport == null ? focus : null),
      viewport: view,
      // Request extra candidates only when there is a fix to refine.
      // The limit is independent of the fix's position within its cell.
      limit: fromOnline && userLocation != null ? 2 * _visibleLimit : null,
      lang: lang,
      prefix: true,
      typos: true,
      abort: _closed.future,
    );
    try {
      results = await find(fromOnline ? online : offline);
    } on http.RequestAbortedException {
      return;
    } on Object catch (e) {
      error = e;
    }
    if (_closed.isCompleted || number <= _shown) return;
    _shown = number;
    if (results != null) {
      _onlineCandidates = fromOnline
          ? (places: results, text: text, viewport: view)
          : null;
      _results = fromOnline
          ? _nearbyBranches(results, text, userLocation, view)
          : results;
    }
    _resultsOnline = fromOnline;
    _error = error;
    _loading = _sent > _shown || (_timer?.isActive ?? false);
    notifyListeners();
  }

  @override
  void dispose() {
    offlineMode?.removeListener(_modeChanged);
    _timer?.cancel();
    _closed.complete();
    super.dispose();
  }
}
