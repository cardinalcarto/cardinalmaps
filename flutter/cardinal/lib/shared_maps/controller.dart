import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:flutter/widgets.dart';
import 'package:shared_maps/shared_maps.dart';

import '../offline/offline_mode.dart';
import '../premium/entitlements.dart';
import '../premium/purchases.dart';
import '../sharing/installation.dart';
import 'delivery.dart';
import 'link.dart';
import 'model.dart';
import 'profile.dart';

export 'package:shared_maps/shared_maps.dart' show MapActionError;

typedef OpenMaps = Future<NativeMaps> Function(String path, List<int> seed);

Future<NativeMaps> _open(String path, List<int> seed) async {
  await initSharedMaps();
  return NativeMaps.open(path: path, seed: seed);
}

/// The foreground app owns one native client. Keep network waits outside the
/// queue of local actions so saving a pin also works without connectivity.
class SharedMaps extends ChangeNotifier with WidgetsBindingObserver {
  SharedMaps({
    required this.folder,
    required this.installation,
    required this.offline,
    required this.entitlements,
    required String server,
    OpenMaps open = _open,
    this.delivery = MapDelivery.new,
    this.pollInterval = const Duration(seconds: 20),
  }) : _openNative = open,

       _base = deliveryEndpoint(server);

  final Future<String> Function() folder;
  final SharingInstallation installation;
  final OfflineMode offline;
  final Entitlements entitlements;
  final OpenMaps _openNative;
  final MapDelivery Function(Uri) delivery;
  final Uri? _base;
  final Duration pollInterval;

  NativeMaps? _native;
  MapDelivery? _http;
  Timer? _poll;
  Future<void>? _started;
  Future<void>? _pumping;
  Future<void> _tail = Future.value();
  // Requests for the same queued map share a completion. A caller waiting
  // for a link should not have to wait for unrelated maps or later polls.
  final _pending = <String, Completer<void>>{};
  final _connected = <String>{};
  final _errors = <String>{};
  final _pollAfter = <String, DateTime>{};
  bool _disposed = false;
  bool _foreground = true;
  bool _failed = false;
  bool _inboxEnabled = false;
  int _blockRevision = 0;
  String? _identity;
  MapProfile _profile = MapProfile.generate();
  bool _profileSaved = false;
  bool _accepted = false;
  List<SharedMap> _maps = const [];

  MapProfile get profile => _profile;
  bool get showNameWarning => !_accepted;

  // Keep acceptance with this installation's maps, outside device backups.
  // It is independent of the unverified-name warning and delivery consent.
  Future<File> _rules() async => File('${await folder()}/rules-v1');

  Future<bool> hasAcceptedRules() async => (await _rules()).exists();

  Future<void> acceptRules() async {
    await (await _rules()).create(recursive: true);
  }

  String? get identity => _identity;
  bool get available => _base != null;
  bool get enabled => available || kDebugMode;
  String? get destination => _base?.toString();
  bool needsConnection(String id) => available && !_connected.contains(id);
  bool canDiscardDraft(SharedMap map) =>
      map.unpublished && (!available || needsConnection(map.id));
  bool get paused => offline.value != false;
  bool get readFailed => _failed;
  bool hasError(String map) => _errors.contains(map);
  List<SharedMap> get maps => _maps;
  SharedMap? find(String map) => maps.where((m) => m.id == map).firstOrNull;

  /// Before checkout, include changes that native sync has already saved
  /// even if its next network request is still in flight. Unchanged maps
  /// keep the same instance when updates are merged.
  Future<bool> changedSince(SharedMap snapshot) => _local(() async {
    if (_disposed || _failed) throw StateError('Shared maps unavailable');
    if (_native != null) await _reload();
    return !identical(snapshot, find(snapshot.id));
  });

  bool get _online =>
      available && _foreground && !paused && !_disposed && !_failed;
  void _notify() {
    if (!_disposed) notifyListeners();
  }

  Future<T> _local<T>(Future<T> Function() action) {
    final next = _tail.then((_) => action());
    _tail = next.then<void>((_) {}, onError: (Object _) {});
    return next;
  }

  Future<void> start() => _started ??= _start();

  Future<void> _start() async {
    if (!enabled) return;
    final binding = WidgetsBinding.instance;
    _foreground =
        binding.lifecycleState == null ||
        binding.lifecycleState == AppLifecycleState.resumed;
    binding.addObserver(this);
    offline.addListener(_connectionChanged);
    installation.addListener(_blocksChanged);
    try {
      // Merely using Cardinal or opening My Maps creates no sharing identity.
      final dir = Directory(await folder());
      if (!await dir.exists() ||
          !await dir
              .list(followLinks: false)
              .any(
                (f) =>
                    f is File &&
                    (f.path.endsWith('.map') ||
                        f.uri.pathSegments.last == 'profile'),
              )) {
        return;
      }
      if (!await installation.hasIdentity()) {
        throw const FormatException('Missing installation');
      }
      await _local(() async {
        await _ensureOpen();
        await _reload(initialDirectory: dir);
      });
      _connectionChanged();
    } on Object {
      _failed = true;
      _notify();
    }
  }

  // Map IDs come from the native vault or the canonical link decoder.
  // The configured URL is public. A missing marker (including pre-upgrade
  // maps) never authorizes delivery. No URL is accepted from a map or link.
  File _binding(String path, String id) => File('$path/$id.delivery');

  Future<void> _clearBinding(String id) async {
    try {
      await _binding(await folder(), id).delete();
    } on PathNotFoundException {
      // Missing consent already keeps this map local. Any other failure
      // must stop a local edit before it enters a previously enabled queue.
    }
    _connected.remove(id);
  }

  Future<void> _loadBinding(Directory dir, String id) async {
    if (!available) return;
    try {
      final file = _binding(dir.path, id);
      if (await file.exists() && await file.readAsString() == destination) {
        _connected.add(id);
      }
    } on FileSystemException {
      // Keep this map local if its binding cannot be read.
    } on FormatException {
      // Malformed bindings also require explicit consent.
    }
  }

  Future<void> _connect(String id) async {
    final file = _binding(await folder(), id);
    final temp = File('${file.path}.part');
    await temp.writeAsString(destination!, flush: true);
    await temp.rename(file.path);
    _connected.add(id);
  }

  Future<void> enableSync(String id) async {
    await start();
    await _local(() async {
      if (!available || _failed || find(id)?.syncs != true) {
        throw StateError('Map unavailable');
      }
      await _connect(id);
      _timer();
      _notify();
    });
    unawaited(sync(id));
  }

  Future<NativeMaps> _ensureOpen() async {
    if (_disposed) throw StateError('Shared maps closed');
    if (_native case final client?) return client;
    final client = await _openNative(await folder(), await installation.seed());
    try {
      _identity = await client.installation();
      final (name, accepted) = await client.profile();
      if (name.isNotEmpty) {
        _profile = MapProfile.decode(name);
        _profileSaved = true;
        _accepted = accepted;
      }
      // A block from shared voices can arrive during either asynchronous
      // read. Apply it before the first local action or startup projection.
      int revision;
      do {
        revision = _blockRevision;
        await client.setBlocked(ids: (await installation.blocked()).toList());
      } while (revision != _blockRevision);
      if (_disposed) throw StateError('Shared maps closed');
      return _native = client;
    } on Object {
      client.dispose();
      rethrow;
    }
  }

  Future<void> _mergeUpdates(
    Map<String, SharedMap> byId,
    Fields updates, {
    Directory? initialDirectory,
  }) async {
    for (final entry in updates.entries) {
      if (entry.value == null) {
        byId.remove(entry.key);
        _pollAfter.remove(entry.key);
        _pending.remove(entry.key)?.complete();
        // A successful deletion also forgets the native map. Retire its
        // delivery binding just as we do for a manual dismissal.
        try {
          await _clearBinding(entry.key);
        } on FileSystemException {
          _connected.remove(entry.key);
        }
      } else {
        if (initialDirectory != null) {
          await _loadBinding(initialDirectory, entry.key);
        }
        byId[entry.key] = SharedMap(entry.value as Fields);
      }
    }
  }

  Future<void> _reload({Directory? initialDirectory}) async {
    final updates = jsonDecode(await _native!.takeUpdates()) as Fields;
    if (updates.isEmpty && !_failed && initialDirectory == null) return;
    final byId = {for (final m in _maps) m.id: m};
    await _mergeUpdates(byId, updates, initialDirectory: initialDirectory);
    // A refused Leave or Delete can bring a map back after a profile
    // change that skipped it. Restore its current name just as at startup.
    final restored = [
      for (final map in _maps)
        if ((map.status == MapStatus.leaving ||
                map.status == MapStatus.deleting) &&
            byId[map.id]?.joined == true)
          map.id,
    ];
    if ((initialDirectory != null || restored.isNotEmpty) && byId.isNotEmpty) {
      // Finish any profile change interrupted between two map writes. For
      // legacy maps, never spread one group's alias to a different group.
      final names = _currentNames(byId.values);
      if (!_profileSaved && names.isNotEmpty) {
        final aliases = names.values.toSet();
        if (aliases.length == 1 && aliases.single.isNotEmpty) {
          final old = MapProfile.decode(aliases.single);
          final upgraded = old.emoji.isEmpty
              ? MapProfile(old.name, _profile.emoji)
              : old;
          _profile = utf8.encode(upgraded.encoded).length <= 512
              ? upgraded
              : old;
        }
      }
      if (names.isNotEmpty) {
        await _applyProfile(_profile, names);
        await _mergeUpdates(
          byId,
          jsonDecode(await _native!.takeUpdates()) as Fields,
        );
      }
    }
    _maps = List.unmodifiable(
      byId.values.toList()..sort((a, b) => a.id.compareTo(b.id)),
    );
    _failed = false;
    _errors.retainAll(_maps.map((m) => m.id).toSet());
    _timer();
    _notify();
    for (final id in restored) {
      if (byId[id]!.pending > 0) unawaited(sync(id));
    }
  }

  Map<String, String> _currentNames(Iterable<SharedMap> maps) => {
    for (final map in maps)
      if (map.joined)
        map.id: map.member(_identity!)!.profile.encoded
      else if (map.status == MapStatus.joining && !map.cancelling)
        map.id: map.joiningName ?? '',
  };

  Future<void> _applyProfile(MapProfile next, Map<String, String> names) async {
    final client = _native!;
    final changed = names.keys
        .where((id) => names[id] != next.encoded)
        .toList();
    // Changing the profile is a local edit on each map. An old delivery
    // binding must not later publish it to a different service.
    for (final id in changed) {
      if (!_connected.contains(id)) await _clearBinding(id);
    }
    if (!_profileSaved || _profile.encoded != next.encoded) {
      await client.saveProfile(name: next.encoded, accepted: _accepted);
      _profileSaved = true;
      _profile = next;
    }
    for (final id in changed) {
      await client.act(
        map: id,
        // Prior delivery consent was already cleared before saveProfile.
        localOnly: false,
        action: jsonEncode({'action': 'profile', 'name': next.encoded}),
      );
    }
  }

  Future<void> updateProfile(MapProfile next) async {
    await start();
    await _local(() async {
      if (!enabled || _failed) throw StateError('Shared maps unavailable');
      if (!avatars.containsKey(next.emoji) || next.name.trim().isEmpty) {
        throw ArgumentError('Invalid profile');
      }
      await _ensureOpen();
      await _applyProfile(next, _currentNames(_maps));
      final previous = _maps;
      await _reload();
      if (identical(previous, _maps)) _notify();
    });
    unawaited(sync());
  }

  void _timer() {
    if (_online && _maps.any(_canSync)) {
      _poll ??= Timer.periodic(pollInterval, (_) {
        // A slow or failed request can take longer than a poll interval.
        if (_pumping == null) unawaited(sync());
      });
    } else {
      _poll?.cancel();
      _poll = null;
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    _foreground = state == AppLifecycleState.resumed;
    _connectionChanged();
  }

  void _connectionChanged() {
    if (_disposed) return;
    _timer();
    if (_online) {
      unawaited(sync());
    } else {
      _http?.close();
      _http = null;
      _clearPending();
    }
    _notify();
  }

  void _blocksChanged() {
    _blockRevision++;
    if (_native == null) return;
    unawaited(
      _local(() async {
        try {
          await _native!.setBlocked(
            ids: (await installation.blocked()).toList(),
          );
          await _reload();
        } on Object {
          // If the block list cannot be read, fail closed until it can.
          _maps = const [];
          _failed = true;
          _connectionChanged();
        }
      }),
    );
  }

  Future<void> block(String author) async {
    if (author == identity) throw StateError('Cannot block yourself');
    await installation.block(author);
    await _tail;
  }

  Future<bool> blocked(String id) => installation.isBlocked(id);

  /// Persist before returning, then try delivery. The native queue owns all
  /// retries, including requests sent just before a process restart.
  Future<String> act(String map, Fields action) async {
    await start();
    final id = await _local(() async {
      if (!enabled || _failed || !available && action['action'] == 'join') {
        throw StateError('Shared maps unavailable');
      }
      final client = await _ensureOpen();
      if (action['action'] == 'discard_draft' && _connected.contains(map)) {
        throw StateError('Sync was enabled');
      }
      if (action['action'] == 'join') {
        final link = SharedMapLink.parse(SharedMapLink.url(action['fragment']));
        if (link == null || find(link.map)?.openBeforeJoining == true) {
          throw StateError('Invitation unavailable');
        }
        // A new membership can reuse the ID of a dismissed map. A crash
        // before _connect must not leave its request bound to an old URL.
        await _clearBinding(link.map);
      }
      if (action['action'] == 'profile') {
        throw ArgumentError('Use updateProfile to change all maps together');
      }
      final creating =
          action['action'] == 'create' || action['action'] == 'join';
      if (creating && !_profileSaved) await _applyProfile(_profile, {});
      // Native validates the current request or edit before applying the
      // plan limits and clearing any earlier delivery consent for local work.
      final id = await client.act(
        map: map,
        action: jsonEncode({...action, if (creating) 'name': _profile.encoded}),
        freePlaceLimit: entitlements.allows(PremiumFeature.sharedMaps)
            ? null
            : freeSharedMapPlaces,
        localOnly: !_connected.contains(map),
      );
      if (!_accepted &&
          action['action'] == 'approve' &&
          (find(map)?.requests.any(
                (r) => r.op == action['request'] && r.profile.name.isNotEmpty,
              ) ??
              false)) {
        // Only approving another person acknowledges the warning. Joining
        // a map or declining a request must leave it available for review.
        try {
          await client.saveProfile(name: _profile.encoded, accepted: true);
          _accepted = true;
        } on Object {
          // The map operation is already durable. If the preference could
          // not be saved, it is safe to show the warning again.
        }
      }
      try {
        if (available && creating) await _connect(id);
      } on FileSystemException {
        // The native action has already committed. Show the new map with
        // sync off, so enabling it can retry saving the binding.
        _connected.remove(id);
      }
      await _reload();
      return id;
    });
    if (!const {
      'visible',
      'acknowledge',
      'forget',
    }.contains(action['action'])) {
      if (action['action'] == 'invite' || action['action'] == 'reset_link') {
        await _publishLink(map);
      } else {
        unawaited(sync(map.isEmpty ? id : map));
      }
    }
    return id;
  }

  // An in-flight poll may already publish the new link. In that case
  // there's no need to wait behind the other maps for our queued turn.
  Future<void> _publishLink(String id) async {
    if (find(id)?.link?.pending != true) return;
    final published = Completer<void>();
    void check() {
      if (!published.isCompleted && find(id)?.link?.pending != true) {
        published.complete();
      }
    }

    addListener(check);
    try {
      await Future.any([sync(id), published.future]);
    } finally {
      removeListener(check);
    }
  }

  /// First share waits for publication. Later shares can use the last
  /// acknowledged link even offline. Another editor may win a concurrent
  /// creation or reset, so always read the resulting link from the map.
  Future<Uri?> invitation(String id) async {
    final map = find(id);
    if (map == null || !map.canManage) return null;
    if (map.link == null) {
      await act(id, {'action': 'invite'});
    } else if (map.link!.pending) {
      await _publishLink(id);
    }
    final current = find(id);
    final invite = current?.link;
    if (current?.canManage != true || invite == null || invite.pending) {
      return null;
    }
    return link(id, invite.id);
  }

  Future<Uri> link(String map, String invite) => _local(() async {
    final fragment = await _native!.fragment(map: map, invite: invite);
    return SharedMapLink.url(fragment);
  });

  bool _canSync(SharedMap map) => map.syncs && _connected.contains(map.id);

  void _clearPending() {
    for (final turn in _pending.values) {
      turn.complete();
    }
    _pending.clear();
  }

  Future<void> sync([String? map]) {
    if (!_online || _native == null) return Future.value();
    final now = DateTime.now();
    for (final m in _maps) {
      // Automatic polls respect each map's Retry-After. An explicit action,
      // including withdrawing a request, may need a different allowance.
      if (map == null && _pollAfter[m.id]?.isAfter(now) == true) continue;
      if (_canSync(m) && (map == null || map == m.id)) {
        _pending.putIfAbsent(m.id, Completer<void>.new);
      }
    }
    final requested = map == null ? null : _pending[map]?.future;
    if (map != null && requested == null) return Future.value();
    final all = _pumping ??= _drain().whenComplete(() {
      _pumping = null;
      if (_pending.isNotEmpty && _online) unawaited(sync());
    });
    return requested ?? all;
  }

  Future<void> _drain() async {
    while (_online && _pending.isNotEmpty) {
      final id = _pending.keys.first;
      final turn = _pending.remove(id)!;
      MapDelivery? transport;
      try {
        transport = _http ??= delivery(_base!);
        var request = await _local<Outgoing?>(() => _native!.begin(map: id));
        var count = 0;
        while (request != null && _online && identical(transport, _http)) {
          if (++count > 128) break; // Give other maps a turn on long logs.
          if (!_inboxEnabled) {
            await installation.enableModerationInbox();
            _inboxEnabled = true;
            if (!_online || !identical(transport, _http)) break;
          }
          final reply = await transport.send(request);
          if (_disposed) return;
          if (reply.retryAfter case final delay?) {
            _pollAfter[id] = DateTime.now().add(delay);
          }
          request = await _local<Outgoing?>(() async {
            final next = await _native!.receive(
              map: id,
              status: reply.status,
              bytes: reply.bytes,
            );
            // Show verified removals and published links immediately, even
            // if the subsequent access request poll is slow.
            if (next != null &&
                (reply.status == HttpStatus.gone ||
                    find(id)?.link?.pending == true)) {
              await _reload();
            }
            return next;
          });
        }
        _pollAfter.remove(id);
        if (_errors.remove(id)) _notify();
      } on Object {
        transport?.close();
        if (identical(_http, transport)) {
          _http = null;
          if (_online && _errors.add(id)) _notify();
        }
      } finally {
        if (!_disposed && !_failed) {
          try {
            await _local(() async {
              if (!_failed) await _reload();
            });
          } on Object {
            _failed = true;
            _clearPending();
            _notify();
          }
        }
        turn.complete();
      }
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _clearPending();
    _poll?.cancel();
    _http?.close();
    offline.removeListener(_connectionChanged);
    installation.removeListener(_blocksChanged);
    WidgetsBinding.instance.removeObserver(this);
    unawaited(_tail.whenComplete(() => _native?.dispose()));
    super.dispose();
  }
}

class SharedMapsScope extends InheritedNotifier<SharedMaps> {
  const SharedMapsScope({
    super.key,
    required SharedMaps maps,
    required super.child,
  }) : super(notifier: maps);

  static SharedMaps? maybeOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<SharedMapsScope>()?.notifier;
  static SharedMaps? maybeRead(BuildContext context) =>
      context.getInheritedWidgetOfExactType<SharedMapsScope>()?.notifier;
  static SharedMaps of(BuildContext context) => maybeOf(context)!;
}
