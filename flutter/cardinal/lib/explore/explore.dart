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

/// One local request per change. No language model session or network lookup.
class ExploreSource {
  ExploreSource({
    this.clock = DateTime.now,
    this.geocoder,
    this.viewport,
    this.offlineMode,
    this.store,
  });

  final DateTime Function() clock;
  final OfflineGeocoder? geocoder;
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
      rust.ExploreStatus.ready =>
        places.isEmpty ? 'No matching places in this area.' : null,
      rust.ExploreStatus.legacy =>
        'Update your downloaded map to use Explore here.',
      rust.ExploreStatus.tooMany => 'Choose up to 16 filters.',
      rust.ExploreStatus.missing || null => 'To see places, move the map to a downloaded area or wait for indexing to finish.',
    };
    return (plan: plan, results: (places: places, message: message));
  }

  rust.ExploreQuery? translate(List<String> expressions) =>
      rust.exploreQuery(chips: expressions);
}

/// A plan is delivered atomically. A newer search always wins, even if an
/// earlier viewport read takes longer. Suggestions never change selections.
class ExploreController extends ChangeNotifier {
  ExploreController(this.source) {
    _history = source.store?.settings
        .watchEveryChange(saveSearchHistory)
        .listen((enabled) {
          if (!enabled) {
            source._sessions.clear();
            if (pending == null) rerank();
          }
        });
  }
  StreamSubscription<bool>? _history;

  final ExploreSource source;
  final active = <ExploreChip>[];
  final suggestions = <ExploreChip>[];
  rust.ExploreQuery? query;
  ExploreResults? results;
  String? message;
  String? pending;
  bool loading = false;
  bool canRetry = false;
  int _generation = 0;

  bool get choosing => pending != null && !loading && suggestions.isNotEmpty;

  List<String> get _expressions => [for (final chip in active) chip.expression];

  void add(ExploreChip chip) {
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
    ++_generation;
    unawaited(_history?.cancel());
    super.dispose();
  }

  void edit() {
    if (pending != null) refresh();
  }

  /// Re-rank in place after a pan, without hiding stable suggestions while
  /// the next tile snapshot loads or interrupting a submitted search.
  void rerank() {
    if (pending != null) return;
    unawaited(_start(++_generation, null));
  }

  void refresh([String? search]) {
    canRetry = false;
    results = null;
    final generation = ++_generation;
    pending = search;
    message = null;
    suggestions.clear();
    query = active.isEmpty ? null : source.translate(_expressions);
    if (search != null && search.length > 240) {
      loading = false;
      message = 'Try a shorter search.';
      notifyListeners();
      return;
    }
    loading = true;
    notifyListeners();
    unawaited(_start(generation, search));
  }

  Future<void> _start(int generation, String? search) async {
    try {
      final response = await source.plan(_expressions, search);
      final plan = response.plan;
      if (generation != _generation) return;
      final selected = plan?.selection;
      if (search != null && selected != null) {
        final expression = selected.expression;
        if (_expressions.contains(expression)) {
          message = 'That filter is already selected.';
          return;
        }
        final next = source.translate([..._expressions, expression]);
        if (next == null) {
          message = 'Try describing the place another way.';
          return;
        }
        active.add((label: selected.label, expression: expression));
        query = next;
        pending = null;
      }
      results = response.results;
      message = null;
      canRetry = false;
      suggestions.clear();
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
      if (suggestions.isEmpty && results == null) {
        message = pending != null
            ? 'Try describing the place another way.'
            : active.isEmpty
            ? 'No suggestions here. Try a different area.'
            : 'No more suggestions. Try removing a filter.';
      }
    } catch (error) {
      if (generation != _generation) return;
      canRetry = true;
      results = null;
      message = source.offlineMode?.value == true
          ? 'Couldn’t search downloaded places. Please try again.'
          : 'Couldn’t load suggestions. Please try again.';
    } finally {
      if (generation == _generation) {
        loading = false;
        notifyListeners();
      }
    }
  }
}
