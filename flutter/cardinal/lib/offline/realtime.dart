/// GTFS-RT for the offline area's feeds, fetched from the public GTFS-RT cache when there's a
/// network. Plans work on the schedule without it.
library;

import 'dart:async';
import 'dart:convert';

import 'package:crypto/crypto.dart';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:routing/routing.dart';

import '../config.dart';
import '../user_agent.dart';
import 'offline_area.dart';

const realtimeExpiry = Duration(minutes: 5);

/// How long the first plan waits for the first fetch in offline mode, where there's
/// likely no network: the fetch goes on, for the next plan.
const offlineFirstFetchWait = Duration(milliseconds: 1500);
const realtimeClockSkew = Duration(seconds: 30);

Uri cachedRealtimeUrl(RealtimeSource source, String cacheUrl) {
  final root = cacheUrl.endsWith('/') ? cacheUrl : '$cacheUrl/';
  final hash = sha256.convert(
    utf8.encode(source.upstreamUrl ?? source.url.toString()),
  );
  return Uri.parse('$root$hash.pb');
}

/// One [RealtimeFeeds] for the current offline area, shared by everything that asks its
/// transit planner (directions and nearby transit), so they fetch each message once.
///
/// The planner keeps what it's given whichever question it came with, so a message one
/// asker took serves the others too. A new area gets new feeds.
class AreaRealtimeFeeds {
  AreaRealtimeFeeds({this.client, this.offline, this.offlineMode});

  /// What real-time messages are fetched with.
  final http.Client? client;

  /// Whether fetching is off (offline mode on, live transit off), asked before each
  /// fetch: while it is, nothing is fetched. Never, without it.
  final Future<bool> Function()? offline;

  /// Whether offline mode is on, for [RealtimeFeeds.offlineMode].
  final Future<bool> Function()? offlineMode;

  /// The real-time feeds of the area they were made for.
  (OfflineArea, RealtimeFeeds)? _feeds;

  /// The real-time feeds of [area].
  RealtimeFeeds of(OfflineArea area) {
    if (_feeds case (final made, final feeds) when made == area) return feeds;
    final feeds = RealtimeFeeds(
      () => area.realtimeSources,
      client: client,
      offline: offline,
      offlineMode: offlineMode,
    );
    _feeds = (area, feeds);
    return feeds;
  }
}

/// The latest message of each [RealtimeSource], fetched again once it's [maxAge] old.
///
/// The planner keeps what it was given until it ages out, so each plan only needs the
/// messages fetched since the last one. A message that can't be fetched is left out:
/// whatever the planner already holds for it stays until it's stale.
///
/// Failed fetches are retried sooner, on demand, without extending the old message's expiry.
/// A missing message (404) isn't a failure: the updater deleted it, so what the planner
/// holds for it is cleared at once.
class RealtimeFeeds {
  RealtimeFeeds(
    this._sources, {
    http.Client? client,
    this.offline,
    this.offlineMode,
    this.cacheUrl = realtimeCacheUrl,
    this.maxAge = const Duration(seconds: 60),
    this.retryAfter = const Duration(seconds: 15),
    this.timeout = const Duration(seconds: 6),
    this._clock = DateTime.now,
  }) : _client = cardinalHttpClient(client);

  /// The messages to fetch, asked for on each fetch: an area's feeds change as it's
  /// downloaded to.
  final Future<List<RealtimeSource>> Function() _sources;
  final http.Client _client;

  /// Whether fetching is off (offline mode on, live transit off), asked before each
  /// fetch: while it is, nothing is fetched, and plans take what already arrived until
  /// it's stale. Never, without it.
  final Future<bool> Function()? offline;

  /// Whether offline mode is on, asked by [fresh] before it waits for the first fetch:
  /// while it is, it waits only [offlineFirstFetchWait]. Never, without it.
  final Future<bool> Function()? offlineMode;

  /// The configured public cache root; empty disables real-time downloads.
  final String cacheUrl;

  /// How old a message may be before it's fetched again.
  final Duration maxAge;

  /// How soon a failed fetch may be retried.
  final Duration retryAfter;

  /// How long a fetch may take, so a plan doesn't wait long on a slow network.
  final Duration timeout;

  /// What time it is: the device's clock, or a test's.
  final DateTime Function() _clock;

  final _nextFetchAt = <(String, String), DateTime>{};

  (String, String) _sourceKey(RealtimeSource source) =>
      (source.feed, source.upstreamUrl ?? source.url.toString());

  /// Expiry is the updater's successful fetch time, not the client's receipt time.
  final _expires = <(String, TransitFeedKind), int>{};
  final _arrived = <(String, TransitFeedKind), TransitFeed>{};

  /// The fetch under way, completing to how many messages it fetched.
  Future<int>? _inFlight;

  /// Whether a fetch has finished, so plans no longer wait for one.
  var _firstDone = false;

  /// The messages that arrived since the last call, for the next plan, after starting a
  /// fetch of those older than [maxAge].
  ///
  /// Until a first fetch has finished, this waits for it, so the first plan has live
  /// data if it's to be had; in offline mode, only [offlineFirstFetchWait]. After that
  /// it never waits: a plan takes what has arrived, and what's being fetched goes to
  /// the next one.
  Future<List<TransitFeed>> fresh() async {
    final fetch = prefetch();
    if (!_firstDone) {
      if (await offlineMode?.call() ?? false) {
        await fetch.timeout(offlineFirstFetchWait, onTimeout: () => 0);
      } else {
        await fetch;
      }
    }
    return _take();
  }

  /// The messages that arrived since the last call, as [fresh] gives them, but never
  /// waiting, not even for the first fetch: for an answer on the schedule first.
  ///
  /// With them comes the current fetch (or check for feeds due), which completes to
  /// whether it fetched new messages, so the plan can be asked again with them.
  /// This works for every refresh, including recovery after a failed fetch.
  ({List<TransitFeed> feeds, Future<bool> pending}) arrived() {
    final pending = prefetch().then(
      (fetched) => fetched > 0,
      onError: (Object _) => false,
    );
    return (feeds: _take(), pending: pending);
  }

  List<TransitFeed> _take() {
    final now = _clock().millisecondsSinceEpoch ~/ 1000;
    for (final key in _expires.keys.toList()) {
      if (now >= _expires[key]!) {
        debugPrint('realtime: ${key.$1} ${key.$2.name}: cache expired');
        _expires.remove(key);
        _arrived.remove(key);
      }
    }
    final arrived = _arrived.values.toList();
    _arrived.clear();
    return arrived;
  }

  /// Starts fetching the messages older than [maxAge], if that isn't under way, for the
  /// next plan to take with [fresh]. Completes to the number of new messages fetched.
  Future<int> prefetch() {
    return _inFlight ??= _fetch().whenComplete(() {
      _inFlight = null;
      // In offline mode nothing was fetched: the first plan after it waits, as the
      // first one of all does.
      if (!_offline) _firstDone = true;
    });
  }

  /// Fetches every message again now, however recently it was fetched, once any fetch
  /// under way is done: for a plan asked after it to take with [fresh]. Completes to
  /// the number of new messages fetched.
  Future<int> refresh() async {
    // Another may start while one is awaited.
    for (var fetch = _inFlight; fetch != null; fetch = _inFlight) {
      await fetch.catchError((Object _) => 0);
    }
    _nextFetchAt.clear();
    return prefetch();
  }

  /// Whether the last fetch was skipped for offline mode.
  var _offline = false;

  Future<int> _fetch() async {
    _offline = false;
    if (cacheUrl.isEmpty) return 0;
    if (await offline?.call() ?? false) {
      _offline = true;
      return 0;
    }
    final sources = await _sources();
    final now = _clock();
    final due = [
      for (final source in sources)
        if (!now.isBefore(_nextFetchAt[_sourceKey(source)] ?? DateTime(0)))
          source,
    ];
    if (due.isEmpty) return 0;
    final watch = Stopwatch()..start();
    final fetched = await Future.wait(due.map(_fetchOne));
    final feeds = fetched.nonNulls.toList();
    debugPrint(
      'cardinal-timing: realtime fetch ${feeds.length}/${due.length} '
      'in ${watch.elapsedMilliseconds} ms',
    );
    return feeds.length;
  }

  Future<TransitFeed?> _fetchOne(RealtimeSource source) async {
    final sourceKey = _sourceKey(source);
    _nextFetchAt[sourceKey] = _clock().add(maxAge);
    final url = cachedRealtimeUrl(source, cacheUrl);
    TransitFeed? failed(String reason) {
      _nextFetchAt[sourceKey] = _clock().add(retryAfter);
      // Upstream URLs may contain credentials; identify the public cache object instead.
      debugPrint(
        'realtime: ${source.feed} ${source.kind.name} '
        '${url.pathSegments.last}: $reason',
      );
      return null;
    }

    final http.Response response;
    try {
      response = await _client.get(url).timeout(timeout);
    } on Object catch (error) {
      return failed('download failed (${error.runtimeType})');
    }
    final key = (source.feed, source.kind);
    if (response.statusCode == 404) {
      // The updater deletes feeds that are empty, stale or invalid. Not a failure to
      // retry soon: drop what the planner holds now, and check on the usual schedule.
      debugPrint(
        'realtime: ${source.feed} ${source.kind.name} '
        '${url.pathSegments.last}: withdrawn',
      );
      if (_expires.remove(key) == null) return null;
      final cleared = TransitFeed(feed: source.feed, kind: source.kind);
      _arrived[key] = cleared;
      return cleared;
    }
    if (response.statusCode != 200) {
      return failed('HTTP ${response.statusCode}');
    }
    if (response.bodyBytes.isEmpty) return failed('empty response');
    final seconds = int.tryParse(
      response.headers['x-amz-meta-fetched-at'] ?? '',
    );
    final now = _clock().millisecondsSinceEpoch ~/ 1000;
    if (seconds == null || seconds < 0) {
      return failed('missing or invalid cache timestamp');
    }
    if (seconds > now + realtimeClockSkew.inSeconds) {
      return failed('cache timestamp ${seconds - now}s ahead of device clock');
    }
    if (now - seconds >= realtimeExpiry.inSeconds) {
      return failed('cache timestamp expired (age ${now - seconds}s)');
    }
    final expires = seconds + realtimeExpiry.inSeconds;
    // A delayed or repeatedly served object must not replace a newer update.
    final previous = _expires[key];
    if (previous != null && expires < previous) {
      return failed('cache timestamp older than previous update');
    }
    if (previous == expires) return null;
    final feed = TransitFeed(
      feed: source.feed,
      kind: source.kind,
      bytes: response.bodyBytes,
      expiresAt: expires,
    );
    _expires[key] = expires;
    _arrived[key] = feed;
    return feed;
  }
}
