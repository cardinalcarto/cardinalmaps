/// The app's one owner of navigation's location fixes, which turn-by-turn, free drive
/// and go mode all take at once.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart';

import 'location_activity.dart';
import 'navigation_location.dart';

/// Navigation's fixes from one [NavigationLocationSource], shared by everyone who wants
/// them: the platform's location channel serves one listener at a time, and a transfer
/// needs both go mode's and turn-by-turn's.
///
/// Each stream [fixes] gives has every fix that comes while it's listened to, and every
/// error saying why they stopped. The source is listened to from when the first stream
/// is until the last is cancelled, so one leaving never stops another's fixes.
///
/// ## The activity
///
/// The source is asked for the [LocationActivity] that suits every stream listened to
/// ([activityFor]): the one whose filtering assumes the least. It only matters on iOS,
/// where it's the Core Location activity type (`NavigationFixes.swift`): driving's keeps
/// fixes to roads, which suits a driver, whose fixes are matched to the roads anyway, but
/// not a walker on a path through a park or a rider on a train. Android takes none
/// (`NavigationFixes.kt`). Since the platform takes the activity only as it starts
/// listening, the source is listened to again whenever a stream starts or stops and
/// changes it.
///
/// ## With the screen off
///
/// A stream asked for with `background` is one whose listener needs fixes with the
/// screen off: a turn-by-turn trip, or go mode from Go until it ends. Free drive for
/// Android Auto isn't: the car's host is bound to the app, which Android counts as
/// foreground with the phone locked (`uidState: BTOP` on the Desktop Head Unit,
/// `docs/android-auto.md`). CarPlay's free drive is: whether iOS counts the CarPlay
/// scene as foreground for location isn't known, so it asks for `background` while the
/// car is connected (`CarLink.freeDriveInBackground`). [background] says whether any
/// such stream is listened to, which is what keeps the platform's foreground service
/// running on Android (`TripNotification`), and what the source is told
/// ([NavigationLocationSource.keepInBackground]), which on iOS allows background
/// updates and their blue indicator only while it's true. It's true as soon as one is, and false only
/// once none has been by the end of the current task, so a listener that lets go of
/// its stream to take another at once, as go mode does when its activity changes,
/// never stops the service in between: once stopped, it can't be started again with
/// the screen off.
///
/// ## Errors
///
/// The streams never end by themselves. When the source's does, they get an error
/// instead, if the source gave none: a [NavigationLocationError] of
/// [LocationProblem.failed]. A stream listened to while fixes have stopped is told why as
/// it starts, unless listening to it starts the source over, which then says for itself.
/// Once the problem is put right, [resume] starts the source over for everyone.
class SharedFixes {
  SharedFixes(this._source) {
    _holding.addListener(() => _source.keepInBackground(_holding.value));
  }

  final NavigationLocationSource _source;

  /// The streams listened to, each with the activity it was asked for.
  final _listeners = <StreamController<NavLocation>, LocationActivity>{};

  /// The streams listened to that were asked for with `background`.
  final _background = <StreamController<NavLocation>>{};

  /// Whether a stream asked for with `background` is listened to: see *With the screen
  /// off*.
  ValueListenable<bool> get background => _holding;
  final _holding = ValueNotifier<bool>(false);

  /// Whether a release of [_holding] is waiting for the end of the task.
  bool _releasing = false;

  /// The source's stream, while it's listened to and hasn't ended.
  StreamSubscription<NavLocation>? _subscription;

  /// Which time the source has been listened to: each start and stop moves it on, so
  /// that nothing from a stream let go of is passed on.
  int _run = 0;

  /// The error the source gave since its last fix, if any: why fixes stopped.
  (Object, StackTrace)? _problem;

  /// What the source is asked for, while it's listened to: while some stream is, and
  /// the source's stream hasn't ended. Null otherwise.
  LocationActivity? get activity => _subscription == null ? null : _activity;
  LocationActivity? _activity;

  /// The activity that suits all of [activities], for the source: walking if any walks,
  /// else cycling if any cycles, else transit if any rides it, else driving. Each assumes
  /// less than the one after it about where the device can go, so its fixes suit the
  /// others too.
  static LocationActivity activityFor(Iterable<LocationActivity> activities) =>
      LocationActivity.values.firstWhere(
        activities.contains,
        orElse: () => LocationActivity.driving,
      );

  /// Fixes while [activity] goes on, from when the stream is listened to until its
  /// subscription is cancelled. It never ends by itself: when fixes stop, it has an error
  /// saying why, as a [NavigationLocationSource]'s does, and [resume] starts them again.
  ///
  /// With [background], the listener needs them with the screen off, and [background]
  /// is true while it's listened to.
  Stream<NavLocation> fixes(
    LocationActivity activity, {
    bool background = false,
  }) {
    late final StreamController<NavLocation> controller;
    controller = StreamController<NavLocation>(
      // Each event is passed on from the source's, as it comes.
      sync: true,
      onListen: () {
        if (background) _hold(controller);
        _join(controller, activity);
      },
      onCancel: () {
        _leave(controller);
        _release(controller);
      },
    );
    return controller.stream;
  }

  void _hold(StreamController<NavLocation> listener) {
    _background.add(listener);
    _holding.value = true;
  }

  /// Lets go of [listener]'s hold, if it had one; the last is let go of once the task
  /// ends with none taken again.
  void _release(StreamController<NavLocation> listener) {
    if (!_background.remove(listener) || _background.isNotEmpty || _releasing) {
      return;
    }
    _releasing = true;
    scheduleMicrotask(() {
      _releasing = false;
      if (_background.isEmpty) _holding.value = false;
    });
  }

  /// Starts the source over, if anyone is listening: after a problem has been put right,
  /// so that fixes come again for every stream.
  void resume() {
    if (_listeners.isNotEmpty) _start();
  }

  void _join(
    StreamController<NavLocation> listener,
    LocationActivity activity,
  ) {
    _listeners[listener] = activity;
    if (_subscription == null || activityFor(_listeners.values) != _activity) {
      _start();
    } else if (_problem case (final error, final stack)) {
      listener.addError(error, stack);
    }
  }

  void _leave(StreamController<NavLocation> listener) {
    _listeners.remove(listener);
    if (_listeners.isEmpty) {
      _stop();
    } else if (_subscription != null &&
        activityFor(_listeners.values) != _activity) {
      _start();
    }
  }

  /// Listens to the source, from the start, for the activity that suits everyone.
  void _start() {
    _stop();
    final run = _run;
    final activity = _activity = activityFor(_listeners.values);
    _subscription = _source
        .fixes(activity)
        .listen(
          (fix) {
            if (run != _run) return;
            _problem = null;
            _each((listener) => listener.add(fix));
          },
          onError: (Object error, StackTrace stack) {
            if (run != _run) return;
            _problem = (error, stack);
            _each((listener) => listener.addError(error, stack));
          },
          onDone: () {
            if (run != _run) return;
            _run++;
            _subscription = null;
            if (_problem != null) return;
            const error = NavigationLocationError(
              LocationProblem.failed,
              'The location stream ended',
            );
            final stack = StackTrace.current;
            _problem = (error, stack);
            _each((listener) => listener.addError(error, stack));
          },
        );
  }

  /// Lets go of the source's stream, if it has one.
  void _stop() {
    _run++;
    final subscription = _subscription;
    _subscription = null;
    // Cancelled now, not awaited: the platform is told to stop before it's told to start
    // again, since its channel keeps calls in order.
    if (subscription != null) unawaited(subscription.cancel());
  }

  /// Does [send] for each stream listened to, even if one stops listening on the way.
  void _each(void Function(StreamController<NavLocation> listener) send) {
    for (final listener in List.of(_listeners.keys)) {
      if (_listeners.containsKey(listener)) send(listener);
    }
  }
}
