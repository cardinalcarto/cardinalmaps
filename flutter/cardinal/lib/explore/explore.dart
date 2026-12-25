import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:geocoder/geocoder.dart' as rust;

import '../geocoder/geocoder.dart';
import '../geocoder/offline_geocoder.dart';
import '../offline/offline_mode.dart';
import '../place/opening_hours.dart';
import '../store/store.dart';

/// Computed leaves in an Explore query. The place's wall clock belongs to
/// the schedule evaluator. Device time is only a ranking hint.
enum ExploreHours {
  openNow('open_now', 'Open now'),
  open24Hours('open_24_hours', 'Open 24 hours');

  const ExploreHours(this.id, this.label);
  final String id;
  final String label;

  bool matches(OpeningHours? hours, DateTime placeTime) {
    if (hours == null) return false;
    return switch (this) {
      openNow => hours.statusAt(placeTime).isOpen,
      open24Hours => hours.alwaysOpen,
    };
  }
}

typedef ExploreResults = ({List<Place> places, String? message});
typedef ExploreResponse = ({rust.ExplorePlan? plan, ExploreResults? results});
typedef ExploreChip = ({String label, String expression});

/// Interpret text and rank suggestions on device. Only the selected filters
/// and visible map bounds are needed by the online place lookup.
class ExploreSource {
  ExploreSource({
    this.clock = DateTime.now,
    this.geocoder,
    this.online,
    this.viewport,
    this.offlineMode,
    this.store,
  });

  final DateTime Function() clock;
  final OfflineGeocoder? geocoder;
  final OnlineGeocoder? online;
  final Viewport? Function()? viewport;
  final OfflineMode? offlineMode;
  final Store? store;
  final List<List<String>> _sessions = [];
  Set<String>? _historyKeys;

  /// Remember completed searches only while this sheet is alive. A tap followed
  /// by undo isn't evidence for the abandoned refinement.
  void remember(List<String> selection) {
    if (selection.isEmpty) return;
    _sessions.add(selection);
    if (_sessions.length > 20) _sessions.removeAt(0);
  }

  Future<rust.ExploreContext> context(Set<String> historyKeys) async {
    Map<String, String> project(Map<String, String> tags) => {
      for (final entry in tags.entries)
        if (historyKeys.contains(entry.key)) entry.key: entry.value,
    };
    final local = store;
    var history = true;
    var saved = <String, Map<String, String>>{};
    var recent = <String, Map<String, String>>{};
    if (local != null) {
      try {
        history = await local.settings.get(saveSearchHistory);
        if (!history) _sessions.clear();
        saved = await local.saved.recentTags();
        if (history) recent = await local.recentSearches.recentTags();
      } catch (error) {
        // Personalization is optional. Never log a query or place.
        debugPrint('Explore history unavailable (${error.runtimeType}).');
        history = false;
      }
    }
    return rust.ExploreContext(
      hour: clock().hour,
      saved: saved.values.map(project).toList(),
      recent: [
        for (final p in recent.entries)
          if (!saved.containsKey(p.key)) project(p.value),
      ],
      selections: history ? List.of(_sessions) : const [],
    );
  }

  Future<ExploreResponse> plan(List<String> selected, String? search) async {
    await rust.initGeocoder();
    final keys = _historyKeys ??= (await rust.exploreHistoryKeys()).toSet();
    final prefs = await context(keys);
    final offline = await offlineMode?.current() == true;
    final bounds = offline ? viewport?.call() : null;
    final response = bounds == null
        ? null
        : await geocoder?.explore((
            chips: selected,
            search: search,
            context: prefs,
            bounds: bounds,
            lang: PlatformDispatcher.instance.locale.languageCode,
          ));
    final plan = response == null
        ? await rust.explorePlan(
            chips: selected,
            search: search,
            context: prefs,
          )
        : response.page.plan;
    if (!offline ||
        (selected.isEmpty && plan?.selection == null) ||
        (search != null && plan?.selection == null)) {
      return (plan: plan, results: null);
    }
    final places = response?.places ?? const <Place>[];
    final message = switch (response?.page.status) {
      rust.ExploreStatus.ready => places.isEmpty ? 'No matching places' : null,
      rust.ExploreStatus.legacy =>
        'Update your downloaded map to use Explore here.',
      rust.ExploreStatus.tooMany => 'Choose up to 16 filters.',
      rust.ExploreStatus.missing ||
      null => 'Download this area to explore offline',
    };
    return (plan: plan, results: (places: places, message: message));
  }

  Future<ExploreResults> onlinePlaces(
    List<String> chips,
    Completer<void> abort,
  ) async {
    final bounds = viewport?.call();
    if (bounds == null) {
      return (
        places: const <Place>[],
        message: 'Move or zoom the map to see places.',
      );
    }
    final lang = PlatformDispatcher.instance.locale.languageCode;
    final places = await online!
        .explore(
          chips: chips,
          viewport: bounds,
          lang: lang,
          abort: abort.future,
        )
        .timeout(
          const Duration(seconds: 15),
          onTimeout: () {
            if (!abort.isCompleted) abort.complete();
            throw TimeoutException('Explore timed out');
          },
        );
    final visible = places.where((place) {
      final LngLat(:lon, :lat) = place.center;
      return lat >= bounds.south &&
          lat <= bounds.north &&
          (bounds.west <= bounds.east
              ? lon >= bounds.west && lon <= bounds.east
              : lon >= bounds.west || lon <= bounds.east);
    }).toList();
    return (
      places: visible,
      message: visible.isEmpty ? 'No matching places in this area.' : null,
    );
  }
}

/// The last selection, viewport or mode wins. Online plans are usable before
/// the request finishes. Offline plans and places share one index snapshot.
class ExploreController extends ChangeNotifier {
  ExploreController(this.source) {
    _history = source.store?.settings
        .watchEveryChange(saveSearchHistory)
        .listen((enabled) {
          if (!enabled) {
            source._sessions.clear();
            if (!_covered && pending == null) _rerank();
          }
        });
  }
  StreamSubscription<bool>? _history;

  final ExploreSource source;
  final active = <ExploreChip>[];
  final suggestions = <ExploreChip>[];
  // Reuse the plan's grouped expressions across pans. The visible chips,
  // classifier inputs and undo history stay independent.
  List<String> _requestChips = const [];
  // Keep one request running through a long pan and one for the latest
  // bounds. A stalled request never delays the next viewport.
  final _requests = <Completer<void>>[];
  ExploreResults? results;
  // During a long pan an older page can be visible until the next one
  // arrives. Only the latest page can be retained across a refinement.
  bool _placesCurrent = false;
  String? _placesError;
  String? _feedback;
  bool _retryPlan = false;
  String? pending;
  bool loading = false;

  String? get message => _placesError ?? _feedback;
  bool get canRetry => _placesError != null || _retryPlan;

  bool get choosing => pending != null && !loading && suggestions.isNotEmpty;

  List<String> get _expressions => [for (final chip in active) chip.expression];

  static const _maxFilters = 16;

  void add(ExploreChip chip) {
    if (active.length >= _maxFilters ||
        _expressions.contains(chip.expression)) {
      return;
    }
    active.add(chip);
    refresh();
  }

  void remove(ExploreChip chip) {
    active.remove(chip);
    refresh();
  }

  void clear() {
    source.remember(_expressions);
    active.clear();
    refresh();
  }

  @override
  void dispose() {
    _cancel();
    unawaited(_history?.cancel());
    super.dispose();
  }

  void edit() {
    if (pending != null) refresh();
  }

  /// Stop work when the sheet is covered. Don't revive it from a history
  /// change underneath a place card.
  bool _covered = false;

  void setCovered(bool covered) {
    _covered = covered;
    if (covered) _cancel();
  }

  void _cancel() {
    for (final request in _requests) {
      if (!request.isCompleted) request.complete();
    }
    _requests.clear();
  }

  void modeChanged() {
    results = null;
    _placesCurrent = false;
    if (_covered) {
      suggestions.clear();
      loading = true;
      return;
    }
    if (pending != null && !loading) {
      notifyListeners();
      _rerank();
    } else {
      refresh(pending);
    }
  }

  bool get _online =>
      source.online != null && source.offlineMode?.value == false;

  /// Online suggestions don't depend on the map. Skip re-reading history
  /// and re-running the classifier on each pan once the plan is ready.
  void viewportChanged() {
    if (_covered) return;
    _placesCurrent = false;
    if (pending != null && loading && results != null) {
      results = null;
      notifyListeners();
    }
    if (_online &&
        _requests.isNotEmpty &&
        loading &&
        (_requestChips.isEmpty || pending != null)) {
      // The classifier will read the latest bounds when its plan is ready.
      return;
    }
    if (pending != null && loading) {
      refresh(pending);
      return;
    }
    final reusePlan =
        _online &&
        _requestChips.isNotEmpty &&
        (!loading || _requests.isNotEmpty);
    unawaited(_start(null, placesOnly: reusePlan || pending != null));
  }

  /// Recompute suggestions without replacing an unresolved choice.
  void _rerank() {
    _cancel();
    unawaited(_start(null, placesOnly: pending != null));
  }

  void refresh([String? search]) {
    _cancel();
    _placesError = null;
    _retryPlan = false;
    if (search == null) {
      _placesCurrent = false;
      _requestChips = const [];
    }
    if (!_placesCurrent) results = null;
    pending = search;
    _feedback = null;
    suggestions.clear();
    if (search != null && search.length > 240) {
      loading = false;
      _feedback = 'Try a shorter search.';
      notifyListeners();
      return;
    }
    loading = true;
    notifyListeners();
    unawaited(_start(search));
  }

  /// A classifier choice isn't a new constraint until the user accepts it.
  bool _applyPlan(rust.ExplorePlan? plan) {
    final selected = plan?.selection;
    if (pending != null && selected != null) {
      final expression = selected.expression;
      if (_expressions.contains(expression)) {
        _feedback = 'That filter is already selected.';
        return false;
      }
      if (active.length >= _maxFilters) {
        _feedback = 'Choose up to 16 filters.';
        return false;
      }
      active.add((label: selected.label, expression: expression));
      pending = null;
      results = null;
      _placesCurrent = false;
    }
    suggestions.clear();
    if (active.length < _maxFilters) {
      for (final option in plan?.choices ?? const <rust.ExploreChoice>[]) {
        final chip = (label: option.label, expression: option.expression);
        if (!active
            .followedBy(suggestions)
            .any(
              (other) =>
                  other.expression == chip.expression ||
                  other.label.toLowerCase() == chip.label.toLowerCase(),
            )) {
          suggestions.add(chip);
        }
      }
    }
    if (pending != null && suggestions.isEmpty) {
      _feedback = 'Try describing the place another way.';
    }
    return pending == null;
  }

  Future<void> _start(String? search, {bool placesOnly = false}) async {
    if (_requests.length == 2) {
      final superseded = _requests.removeLast();
      if (!superseded.isCompleted) superseded.complete();
    }
    final request = Completer<void>();
    _requests.add(request);
    var resolvingSearch = search != null;
    try {
      // Offline results and refinements always come from the same query.
      var response = placesOnly && _online
          ? null
          : await source.plan(_expressions, search);
      if (!_requests.contains(request)) return;
      if (pending == null || !placesOnly) {
        _feedback = null;
        _retryPlan = false;
      }
      resolvingSearch = false;
      if (!placesOnly && !_applyPlan(response?.plan)) {
        // Keep the accepted chips' page only for the same viewport. A
        // pan or tab switch can require a fresh page even without a choice.
        if (active.isEmpty || _placesCurrent) return;
        response = _online && _requestChips.isNotEmpty
            ? null
            : await source.plan(_expressions, null);
        if (!_requests.contains(request)) return;
      }
      if (response != null) {
        _requestChips = response.plan?.requestChips ?? const [];
      }
      if (active.isNotEmpty && _online) {
        if (_requestChips.isEmpty) throw StateError('Missing Explore query');
        if (loading && !placesOnly) {
          // Unresolved choices are ready. Further pans can now refresh
          // the accepted chips while this places request is in flight.
          if (pending != null) loading = false;
          notifyListeners();
        }
        if (!_requests.contains(request)) return;
        final page = await source.onlinePlaces(_requestChips, request);
        if (!_requests.contains(request)) return;
        results = page;
      } else {
        results = response?.results;
      }
      _placesCurrent = _requests.lastOrNull == request;
      _placesError = null;
      if (pending == null &&
          !placesOnly &&
          suggestions.isEmpty &&
          results == null) {
        _feedback = active.isEmpty
            ? 'No suggestions here. Try a different area.'
            : 'No more suggestions. Try removing a filter.';
      }
    } catch (error) {
      if (_requests.lastOrNull != request) {
        _requests.remove(request);
        return;
      }
      final placesFailed = active.isNotEmpty && !resolvingSearch;
      final errorMessage = source.offlineMode?.value == true
          ? 'Couldn’t search downloaded places. Please try again.'
          : placesFailed
          ? 'Couldn’t load places. Please try again.'
          : 'Couldn’t load suggestions. Please try again.';
      if (placesFailed) {
        results = null;
        _placesCurrent = false;
        _placesError = errorMessage;
      } else {
        _retryPlan = true;
        _feedback = errorMessage;
      }
    } finally {
      final latest = _requests.lastOrNull == request;
      if (_requests.remove(request)) {
        // A newer response supersedes every earlier viewport, even if
        // the HTTP client or offline index delivers it after cancellation.
        if (latest) _cancel();
        loading = false;
        notifyListeners();
      }
    }
  }
}
