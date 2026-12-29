import 'dart:async';

import 'package:cardinal/developer/developer_mode.dart';
import 'package:cardinal/navigation/location_activity.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/navigation/road_matcher.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_location.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/offline/offline_area.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_navigation.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_session_recorder.dart';

/// A controller over fakes, and the fakes, for one test.
class Harness {
  Harness({
    String language = 'pt-PT',
    SettingsStore? settings,
    this.recorder,
    RoadMatcher? roadMatcher,
  }) : settings = settings ?? SettingsStore.inMemory(),
       route = fakeRoute([
         [1.52, 42.50],
         [1.53, 42.51],
       ], language: language) {
    controller = NavigationController(
      routes: routes,
      location: SharedFixes(location),
      speaker: speaker,
      screen: screen,
      matcher: roadMatcher ?? matcher,
      settings: this.settings,
      startSession: sessions.call,
      recorder: recorder,
    );
  }

  /// What records the trip, if anything does.
  final FakeSessionRecorder? recorder;

  final SettingsStore settings;

  final routes = FakeRoutes();
  final location = FakeNavigationLocation();
  final speaker = FakeSpeaker();
  final screen = FakeScreenWake();
  final sessions = FakeSessions();
  final matcher = FakeRoadMatcher();
  late final NavigationController controller;

  /// The route started with, its announcements in the harness's language.
  final DirectionsRoute route;

  NavigationState get state => controller.state;
  FakeTripSession get session => sessions.last;

  void start(
    FakeAsync async, {
    TravelMode mode = TravelMode.driving,
    bool wheelchair = false,
  }) {
    controller.start(route: route, mode: mode, wheelchair: wheelchair);
    async.flushMicrotasks();
  }

  /// Sends [fix] (a good one by default) and lets the controller handle it.
  void fix(FakeAsync async, [NavLocation? fix]) {
    location.send(fix ?? fakeFix(42.5, 1.52));
    async.flushMicrotasks();
  }

  /// Starts and gets on the route.
  void onRoute(FakeAsync async) {
    start(async);
    fix(async);
    expect(state, NavigationState.onRoute);
  }

  /// Starts, gets on the route, and leaves it.
  void offRoute(FakeAsync async) {
    onRoute(async);
    session.next = fakeUpdate(deviation: NavDeviation.offRoute);
    fix(async);
    expect(state, NavigationState.offRoute);
  }

  /// Leaves the route and waits out the hold, so a new route is asked for.
  void rerouting(FakeAsync async) {
    offRoute(async);
    async.elapse(offRouteHold);
    expect(state, NavigationState.rerouting);
  }
}

void fakeAsync(
  void Function(FakeAsync async, Harness h) body, {
  String language = 'pt-PT',
  FakeSessionRecorder? recorder,
  RoadMatcher Function()? roadMatcher,
}) {
  FakeAsync().run((async) {
    final h = Harness(
      language: language,
      recorder: recorder,
      // Made in the fake zone, as everything it opens must be.
      roadMatcher: roadMatcher?.call(),
    );
    body(async, h);
    // Leaves nothing running between tests.
    unawaited(h.controller.end());
    async.flushMicrotasks();
    async.flushTimers();
  });
}

DirectionsRoute newRoute() => fakeRoute([
  [1.60, 42.60],
  [1.53, 42.51],
]);

void main() {
  group('transitions', () {
    test('idle to acquiring, on start: listens and keeps the screen on', () {
      fakeAsync((async, h) {
        expect(h.state, NavigationState.idle);
        h.start(async, mode: TravelMode.cycling);
        expect(h.state, NavigationState.acquiring);
        expect(h.controller.mode, TravelMode.cycling);
        expect(h.controller.route, same(h.route));
        expect(h.location.activities, [LocationActivity.cycling]);
        expect(h.location.listening, isTrue);
        expect(h.screen.on, isTrue);
        expect(h.speaker.languages, ['pt-PT']);
        expect(h.controller.language, 'pt-PT');
        expect(h.sessions.started, isEmpty);
      });
    });

    test('acquiring to on route, on the first fix good enough to start', () {
      fakeAsync((async, h) {
        h.start(async);
        h.fix(async, fakeFix(42.5, 1.52, accuracy: acquiringAccuracy + 1));
        expect(h.state, NavigationState.acquiring);
        expect(h.sessions.started, isEmpty);
        expect(h.controller.lastFixAt, isNotNull);

        final good = fakeFix(42.5, 1.52, accuracy: acquiringAccuracy);
        h.fix(async, good);
        expect(h.state, NavigationState.onRoute);
        final (route, mode, from) = h.sessions.started.single;
        expect(route, same(h.route.navigable));
        expect(mode, NavigationMode.driving);
        expect(from, good);
        expect(h.controller.update, isNotNull);
      });
    });

    test('acquiring to idle, on end', () {
      fakeAsync((async, h) {
        h.start(async);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        expect(h.location.listening, isFalse);
        expect(h.screen.on, isFalse);
        expect(h.speaker.stopped, 1);
      });
    });

    test('on route to off route, when the session says so', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        // Off the step but still on the route isn't off it.
        h.session.next = fakeUpdate(deviation: NavDeviation.offStep);
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        expect(h.state, NavigationState.offRoute);
      });
    });

    test('on route to arrived, when the trip completes, and it stays', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.session.next = fakeUpdate(status: TripStatus.complete);
        h.fix(async);
        expect(h.state, NavigationState.arrived);
        // Keep the arrival screen without holding GPS or keeping the screen on.
        async.elapse(const Duration(hours: 1));
        expect(h.state, NavigationState.arrived);
        expect(h.location.listening, isFalse);
        expect(h.screen.on, isFalse);
      });
    });

    test('on route to idle, on end: lets go of everything', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        final session = h.session;
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        expect(session.disposed, isTrue);
        expect(h.location.listening, isFalse);
        expect(h.screen.on, isFalse);
        expect(h.speaker.stopped, 1);
        expect(h.controller.route, isNull);
        expect(h.controller.update, isNull);
        expect(h.controller.lastFixAt, isNull);
      });
    });

    test('off route to on route, back on the line before the hold ends', () {
      fakeAsync((async, h) {
        h.offRoute(async);
        async.elapse(offRouteHold ~/ 2);
        h.session.next = fakeUpdate();
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        async.elapse(offRouteHold * 2);
        expect(h.state, NavigationState.onRoute);
        expect(h.routes.rerouted, isEmpty);
        expect(h.speaker.log, ['(stop)']);
      });
    });

    test('off route to rerouting, still off after the hold', () {
      fakeAsync((async, h) {
        h.offRoute(async);
        final from = fakeFix(42.49, 1.50);
        h.fix(async, from);
        async.elapse(offRouteHold - const Duration(milliseconds: 1));
        expect(h.state, NavigationState.offRoute);
        async.elapse(const Duration(milliseconds: 1));
        expect(h.state, NavigationState.rerouting);
        final question = h.routes.rerouted.single;
        expect(question.mode, TravelMode.driving);
        expect(question.from, const LngLat(1.50, 42.49));
        expect(question.to, const LngLat(1.53, 42.51));
        expect(h.session.rerouteFrom.single, from);
      });
    });

    test(
      'a trip walked by wheelchair asks for its new route by wheelchair',
      () {
        fakeAsync((async, h) {
          h.start(async, mode: TravelMode.walking, wheelchair: true);
          expect(h.controller.wheelchair, isTrue);
          h.fix(async);
          h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
          h.fix(async);
          async.elapse(offRouteHold);
          final question = h.routes.rerouted.single;
          expect(question.mode, TravelMode.walking);
          expect(question.wheelchair, isTrue);
        });
      },
    );

    test('a trip walked on foot asks for its new route on foot', () {
      fakeAsync((async, h) {
        h.start(async, mode: TravelMode.walking);
        expect(h.controller.wheelchair, isFalse);
        h.fix(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold);
        final question = h.routes.rerouted.single;
        expect(question.mode, TravelMode.walking);
        expect(question.wheelchair, isFalse);
      });
    });

    for (final mode in [TravelMode.walking, TravelMode.cycling]) {
      test('no long-distance reroute for ${mode.label}', () {
        fakeAsync((async, h) {
          h.start(async, mode: mode);
          h.fix(async);
          h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
          h.fix(async, fakeFix(46, 1.52));
          async.elapse(offRouteHold);
          expect(h.routes.rerouted, isEmpty);
          expect(h.controller.rerouteFailure, RerouteFailure.noRoute);
        });
      });
    }

    test('wheelchair means nothing to a trip that is not walked', () {
      fakeAsync((async, h) {
        h.start(async, wheelchair: true);
        expect(h.controller.wheelchair, isFalse);
        h.fix(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold);
        expect(h.routes.rerouted.single.wheelchair, isFalse);
      });
    });

    test('off route to idle, on end, and the hold does nothing after', () {
      fakeAsync((async, h) {
        h.offRoute(async);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        async.elapse(offRouteHold * 2);
        expect(h.state, NavigationState.idle);
        expect(h.routes.rerouted, isEmpty);
      });
    });

    test('chooses against the route and fixes at request time', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        final original = h.controller.route!;
        final departure = fakeFix(42.49, 1.50);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          geometryIndex: 3,
        );
        h.fix(async, departure);
        async.elapse(offRouteHold);
        final context = h.routes.rerouted.single.context;
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          geometryIndex: 4,
        );
        h.fix(async, fakeFix(42.48, 1.49));
        expect(context.previous, same(original.navigable));
        expect(context.geometryIndex, 3);
        expect(context.origin, departure);
        expect(context.fixes.last, departure);
      });
    });

    test('rerouting to on route, along the new route from the latest fix', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        // The old route keeps following you while the request runs.
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          stepIndex: 1,
        );
        final latest = fakeFix(42.48, 1.49);
        h.fix(async, latest);
        expect(h.state, NavigationState.rerouting);
        expect(h.controller.update!.stepIndex, 1);

        final route = newRoute();
        h.session.next = fakeUpdate();
        h.routes.rerouted.single.answer.complete(route);
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.controller.route, same(route));
        final (navigable, from) = h.session.replaced.single;
        expect(navigable, same(route.navigable));
        expect(from, latest);
        expect(h.controller.rerouteFailure, isNull);
      });
    });

    test('rerouting to off route on failure, trying again after a backoff', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.routes.rerouted.single.answer.completeError(
          const DirectionsError(
            kind: DirectionsErrorKind.failed,
            message: 'broken',
          ),
        );
        async.flushMicrotasks();
        expect(h.state, NavigationState.offRoute);
        expect(h.controller.rerouteFailure, RerouteFailure.failed);

        async.elapse(rerouteBackoff - const Duration(milliseconds: 1));
        expect(h.routes.rerouted, hasLength(1));
        async.elapse(const Duration(milliseconds: 1));
        expect(h.state, NavigationState.rerouting);
        expect(h.routes.rerouted, hasLength(2));

        // Each failure waits twice as long, up to the most.
        h.routes.rerouted.last.answer.completeError(const OutsideOfflineArea());
        async.flushMicrotasks();
        expect(h.controller.rerouteFailure, RerouteFailure.outsideOfflineArea);
        async.elapse(rerouteBackoff * 2 - const Duration(milliseconds: 1));
        expect(h.routes.rerouted, hasLength(2));
        async.elapse(const Duration(milliseconds: 1));
        expect(h.routes.rerouted, hasLength(3));
        for (var i = 0; i < 4; i++) {
          h.routes.rerouted.last.answer.completeError(const NoOfflineArea());
          async.flushMicrotasks();
          async.elapse(maxRerouteBackoff);
        }
        expect(h.routes.rerouted, hasLength(7));
        expect(h.controller.rerouteFailure, RerouteFailure.noOfflineArea);
      });
    });

    test('rerouting to off route with no route keeps the reason', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        const none = DirectionsError(
          kind: DirectionsErrorKind.noRoute,
          message: 'no path',
        );
        h.routes.rerouted.single.answer.completeError(none);
        async.flushMicrotasks();
        expect(h.state, NavigationState.offRoute);
        expect(h.controller.rerouteFailure, RerouteFailure.noRoute);
        expect(h.controller.rerouteError, none);
        // Kept while still off the route, until you're back on it.
        h.fix(async);
        expect(h.controller.rerouteFailure, RerouteFailure.noRoute);
        h.session.next = fakeUpdate();
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        expect(h.controller.rerouteFailure, isNull);
      });
    });

    test('rerouting to idle, on end, dropping the late answer', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        final session = h.session;
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        expect(session.replaced, isEmpty);
      });
    });

    test('arrived to idle, on end', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.session.next = fakeUpdate(status: TripStatus.complete);
        h.fix(async);
        expect(h.state, NavigationState.arrived);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        expect(h.location.listening, isFalse);
        expect(h.screen.on, isFalse);
      });
    });
  });

  group('rerouting', () {
    test(
      'rejoining supersedes a pending answer, even during context lookup',
      () {
        fakeAsync((async, h) {
          h.rerouting(async);
          final context = FakeRouteContext();
          h.matcher.context = context;
          h.matcher.contextHold = Completer();
          h.routes.rerouted.single.answer.complete(newRoute());
          async.flushMicrotasks();
          h.session.next = fakeUpdate();
          h.fix(async);
          expect(h.state, NavigationState.rerouting);
          h.session.next = fakeUpdate(spoken: fakeSpoken('back', 'Turn left'));
          h.fix(async);
          expect(h.state, NavigationState.onRoute);
          expect(h.speaker.said, ['Turn left']);
          h.matcher.contextHold!.complete();
          async.flushMicrotasks();
          expect(context.isDisposed, isTrue);
          expect(h.session.replaced, isEmpty);
          expect(h.controller.route, same(h.route));
        });
      },
    );

    test('a second departure waits for an obsolete request to finish', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.session.next = fakeUpdate();
        h.fix(async);
        h.fix(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(minRerouteInterval + offRouteHold);
        expect(h.routes.rerouted, hasLength(1));
        expect(h.state, NavigationState.offRoute);
        final latest = fakeFix(42.48, 1.49);
        h.fix(async, latest);
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        expect(h.routes.rerouted, hasLength(2));
        expect(h.routes.rerouted.last.context.origin, latest);
        expect(h.state, NavigationState.rerouting);
        expect(h.controller.rerouteFailure, isNull);
      });
    });

    test('arrival during rerouting wins over a late response', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.session.next = fakeUpdate(status: TripStatus.complete);
        h.fix(async);
        expect(h.state, NavigationState.arrived);
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.session.replaced, isEmpty);
        expect(h.state, NavigationState.arrived);
      });
    });

    test('waits the least time between reroutes', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.session.next = fakeUpdate();
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);

        // Off the new route at once: the hold ends before the interval does.
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold);
        expect(h.state, NavigationState.offRoute);
        expect(h.routes.rerouted, hasLength(1));
        async.elapse(minRerouteInterval - offRouteHold * 2);
        expect(h.routes.rerouted, hasLength(1));
        async.elapse(offRouteHold);
        expect(h.state, NavigationState.rerouting);
        expect(h.routes.rerouted, hasLength(2));
      });
    });

    test(
      'an update that completes the trip off route goes on route, then arrived',
      () {
        fakeAsync((async, h) {
          h.offRoute(async);
          h.session.next = fakeUpdate(status: TripStatus.complete);
          h.fix(async);
          expect(h.state, NavigationState.arrived);
        });
      },
    );

    test('maps errors to failures', () {
      expect(
        RerouteFailure.of(
          const DirectionsError(kind: DirectionsErrorKind.noRoute, message: ''),
        ),
        RerouteFailure.noRoute,
      );
      expect(
        RerouteFailure.of(
          const DirectionsError(kind: DirectionsErrorKind.failed, message: ''),
        ),
        RerouteFailure.failed,
      );
      expect(
        RerouteFailure.of(const OutsideOfflineArea()),
        RerouteFailure.outsideOfflineArea,
      );
      expect(
        RerouteFailure.of(const NoOfflineArea()),
        RerouteFailure.noOfflineArea,
      );
      expect(RerouteFailure.of(StateError('x')), RerouteFailure.failed);
    });
  });

  group('fixes', () {
    test('are handled one at a time, keeping only the newest waiting', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        final session = h.session;
        session.hold = Completer();
        h.fix(async, fakeFix(1, 1));
        h.fix(async, fakeFix(2, 2));
        h.fix(async, fakeFix(3, 3));
        expect(session.inFlight, 1);
        session.hold!.complete();
        session.hold = null;
        async.flushMicrotasks();
        expect(session.mostInFlight, 1);
        expect([for (final f in session.fixes) f.lat], [1, 3]);
      });
    });

    test('keep the time of the last one, even one too poor to use', () {
      fakeAsync((async, h) {
        h.start(async);
        h.fix(
          async,
          fakeFix(42.5, 1.52, accuracy: 500, timestampMs: 1763000001234),
        );
        expect(
          h.controller.lastFixAt,
          DateTime.fromMillisecondsSinceEpoch(1763000001234),
        );
      });
    });

    test('stopping is a problem on the trip, not a state, until one comes', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.location.fail(const NavigationLocationError(LocationProblem.denied));
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.controller.locationProblem, LocationProblem.denied);

        unawaited(h.location.close());
        async.flushMicrotasks();
        expect(h.controller.locationProblem, LocationProblem.denied);
        unawaited(h.controller.resumeLocation());
        async.flushMicrotasks();
        expect(h.location.listening, isTrue);
        h.fix(async);
        expect(h.controller.locationProblem, isNull);

        h.location.fail(StateError('broken'));
        async.flushMicrotasks();
        expect(h.controller.locationProblem, LocationProblem.failed);
      });
    });

    test('a stream that ends by itself is a failure', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        unawaited(h.location.close());
        async.flushMicrotasks();
        expect(h.controller.locationProblem, LocationProblem.failed);
        expect(h.state, NavigationState.onRoute);
      });
    });
  });

  group('speech', () {
    test('says each announcement once, across fixes and a new route', () {
      fakeAsync((async, h) {
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Head north'));
        h.onRoute(async);
        h.fix(async);
        h.session.next = fakeUpdate(spoken: fakeSpoken('b', 'Turn left'));
        h.fix(async);
        h.fix(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold);
        h.session.next = fakeUpdate(spoken: fakeSpoken('c', 'Head south'));
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        h.fix(async);
        expect(h.speaker.said, ['Head north', 'Turn left', 'Head south']);
      });
    });

    group('roundabouts', () {
      const entry = NavSpokenInstruction(
        utteranceId: 'enter',
        text: 'Take the second exit.',
        triggerDistanceBeforeManeuver: 5,
      );
      const combined = NavSpokenInstruction(
        utteranceId: 'start',
        text: 'Drive north. Then Take the second exit.',
        triggerDistanceBeforeManeuver: 21,
      );

      void approach(FakeAsync async, Harness h, {double meters = 21}) {
        h.rerouting(async);
        h.speaker.log.clear();
        h.session.next = fakeUpdate(
          spoken: combined,
          toManeuver: meters,
          location: fakeFix(42.5, 1.52, speed: 6),
        );
        h.routes.rerouted.single.answer.complete(
          fakeRoute(
            [
              [1.60, 42.60],
              [1.53, 42.51],
            ],
            navigationSteps: [
              NavStep(
                instruction: 'Drive north.',
                distance: meters,
                duration: meters / 6,
                exits: const [],
                visualInstructions: [
                  fakeVisual(
                    fakeContent('Enter', type: ManeuverType.roundabout),
                  ),
                ],
                spokenInstructions: const [combined, entry],
                geometry: const [],
                geometryStart: 0,
              ),
              fakeManeuverStep('Exit', type: ManeuverType.exitRoundabout),
              fakeManeuverStep('Turn right', type: ManeuverType.turn),
            ],
          ),
        );
        async.flushMicrotasks();
      }

      test('a short approach, repeat and quick exit give one instruction', () {
        fakeAsync((async, h) {
          // A recorded reroute started 21 m before an 11 m roundabout.
          approach(async, h);
          expect(h.speaker.said, [entry.text]);
          h.session.next = fakeUpdate(spoken: entry, toManeuver: 5);
          h.fix(async);
          h.session.next = fakeUpdate(
            stepIndex: 1,
            spoken: fakeSpoken('exit'),
            location: fakeFix(42.5, 1.52, speed: 5.8),
            toManeuver: 11,
          );
          h.fix(async);
          expect(h.speaker.said, [entry.text]);

          // No announcement due yet, but stop any remaining audio now.
          h.session.next = fakeUpdate(stepIndex: 2);
          h.fix(async);
          h.session.next = fakeUpdate(stepIndex: 2, spoken: fakeSpoken('turn'));
          h.fix(async);
          expect(h.speaker.log, [entry.text, '(stop)', 'say turn']);
        });
      });

      test('a standalone exit can also give the next turn', () {
        fakeAsync((async, h) {
          approach(async, h, meters: 120);
          h.session.next = fakeUpdate(
            stepIndex: 1,
            spoken: fakeSpoken('exit', 'Exit, then keep right.'),
            toManeuver: 10,
          );
          h.fix(async);
          expect(h.speaker.said.last, 'Exit, then keep right.');
        });
      });

      test('a longer approach and circle keep reminders until the exit', () {
        fakeAsync((async, h) {
          approach(async, h, meters: 120);
          h.session.next = fakeUpdate(spoken: entry, toManeuver: 5);
          h.fix(async);
          h.session.next = fakeUpdate(
            stepIndex: 1,
            spoken: fakeSpoken('exit'),
            toManeuver: 80,
          );
          h.fix(async);
          h.session.next = fakeUpdate(stepIndex: 2, spoken: fakeSpoken('turn'));
          h.fix(async);
          expect(h.speaker.log, [
            combined.text,
            entry.text,
            'say exit',
            '(stop)',
            'say turn',
          ]);
        });
      });

      test(
        'a departure discards the old circle without stopping the earcon',
        () {
          fakeAsync((async, h) {
            approach(async, h);
            h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
            h.fix(async);
            async.elapse(minRerouteInterval);
            h.session.next = fakeUpdate(
              stepIndex: 2,
              spoken: fakeSpoken('turn'),
            );
            h.routes.rerouted.last.answer.complete(newRoute());
            async.flushMicrotasks();
            expect(h.speaker.log, [
              entry.text,
              '(stop)',
              '(earcon)',
              'say turn',
            ]);
          });
        },
      );
    });

    test('leaving the route cuts off what is being said, once', () {
      fakeAsync((async, h) {
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.onRoute(async);
        expect(h.speaker.log, ['Turn left']);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        expect(h.speaker.log, ['Turn left', '(stop)']);

        // Staying off, rerouting, and a failed reroute that goes back to off route don't
        // cut anything off again: only the move off the route does.
        h.fix(async);
        async.elapse(offRouteHold);
        expect(h.state, NavigationState.rerouting);
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        expect(h.state, NavigationState.offRoute);
        h.fix(async);
        expect(h.speaker.stopped, 1);
      });
    });

    test('plays the earcon on the first request for each departure', () {
      fakeAsync((async, h) {
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.onRoute(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        expect(h.speaker.log, ['Turn left', '(stop)']);

        // The hold comes first. Only the first request gets the earcon.
        h.fix(async);
        async.elapse(offRouteHold);
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        h.fix(async);
        async.elapse(rerouteBackoff);
        expect(h.routes.rerouted, hasLength(2));
        h.fix(async);
        expect(h.speaker.log, ['Turn left', '(stop)', '(earcon)']);

        // Leaving again has to wait for the interval before sounding.
        h.session.next = fakeUpdate();
        h.routes.rerouted.last.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        expect(h.speaker.log.last, '(stop)');
        async.elapse(minRerouteInterval);
        expect(h.speaker.log, [
          'Turn left',
          '(stop)',
          '(earcon)',
          '(stop)',
          '(earcon)',
        ]);
      }, language: 'en-GB');
    });

    test('the earcon needs no translation', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        expect(h.speaker.log, ['(stop)', '(earcon)']);
        expect(h.speaker.said, isEmpty);
      }, language: 'de-DE');
    });

    test("the old route's announcements aren't said off it, or late", () {
      fakeAsync((async, h) {
        h.offRoute(async);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          spoken: fakeSpoken('a', 'Turn left'),
        );
        h.fix(async);
        async.elapse(offRouteHold);
        expect(h.state, NavigationState.rerouting);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          spoken: fakeSpoken('b', 'Turn right'),
        );
        h.fix(async);
        expect(h.state, NavigationState.rerouting);

        // No route came; back on the line, the ones that came due while off stay unsaid.
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        h.session.next = fakeUpdate(spoken: fakeSpoken('b', 'Turn right'));
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        h.session.next = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.fix(async);
        expect(h.speaker.said, isEmpty);
      });
    });

    test('speaking picks up back on the line', () {
      fakeAsync((async, h) {
        h.offRoute(async);
        h.session.next = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.fix(async);
        expect(h.state, NavigationState.onRoute);
        expect(h.speaker.said, ['Turn left']);
      });
    });

    test('speaking picks up with the new route', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.session.next = fakeUpdate(spoken: fakeSpoken('n', 'Head south'));
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        h.session.next = fakeUpdate(spoken: fakeSpoken('m', 'Turn right'));
        h.fix(async);
        expect(h.speaker.said, ['Head south', 'Turn right']);
      });
    });

    test('an arrival that comes with getting back on the line is said', () {
      fakeAsync((async, h) {
        h.offRoute(async);
        h.session.next = fakeUpdate(
          status: TripStatus.complete,
          spoken: fakeSpoken('z', 'You have arrived'),
        );
        h.fix(async);
        expect(h.state, NavigationState.arrived);
        expect(h.speaker.said, ['You have arrived']);
      });
    });
  });

  group('mute', () {
    /// The stored setting, read in [async]'s time.
    bool? stored(FakeAsync async, SettingsStore settings) {
      bool? value;
      unawaited(settings.get(navigationMuted).then((v) => value = v));
      async.flushMicrotasks();
      return value;
    }

    test('stops what is being said, and says nothing more', () {
      fakeAsync((async, h) {
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.onRoute(async);
        var notified = 0;
        h.controller.addListener(() => notified++);
        h.controller.setMuted(true);
        expect(h.controller.muted, isTrue);
        expect(notified, 1);
        expect(h.speaker.log, ['Turn left', '(stop)']);

        h.session.next = fakeUpdate(spoken: fakeSpoken('b', 'Turn right'));
        h.fix(async);
        expect(h.speaker.said, ['Turn left']);
        // Muting again does nothing more.
        h.controller.setMuted(true);
        expect(h.speaker.stopped, 1);
      });
    });

    test('mute silences speech and the rerouting earcon', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.controller.setMuted(true);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        expect(h.state, NavigationState.offRoute);
        expect(h.speaker.said, isEmpty);

        // Nor with the new route.
        async.elapse(offRouteHold);
        expect(h.speaker.log, isNot(contains('(earcon)')));
        h.session.next = fakeUpdate(spoken: fakeSpoken('n', 'Head south'));
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.speaker.said, isEmpty);
      }, language: 'en-GB');
    });

    test('unmuted, the next announcement is said, and none passed over', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.controller.setMuted(true);
        h.session.next = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.fix(async);
        h.controller.setMuted(false);
        expect(h.controller.muted, isFalse);
        // Unmuting says nothing by itself, and what came due while muted isn't said
        // late.
        expect(h.speaker.said, isEmpty);
        h.fix(async);
        expect(h.speaker.said, isEmpty);
        h.session.next = fakeUpdate(spoken: fakeSpoken('b', 'Turn right'));
        h.fix(async);
        expect(h.speaker.said, ['Turn right']);

        // Rerouting is audible again.
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold);
        expect(h.speaker.log.last, '(earcon)');
        expect(h.speaker.said, ['Turn right']);
      }, language: 'en-GB');
    });

    test('persists across trips, as the setting', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.controller.setMuted(true);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.controller.muted, isTrue);
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.onRoute(async);
        expect(h.controller.muted, isTrue);
        expect(h.speaker.said, isEmpty);
        expect(stored(async, h.settings), isTrue);

        h.controller.setMuted(false);
        async.flushMicrotasks();
        expect(stored(async, h.settings), isFalse);
      });
    });

    test('a new controller starts muted with the setting on', () {
      FakeAsync().run((async) {
        final settings = SettingsStore.inMemory();
        unawaited(settings.set(navigationMuted, true));
        async.flushMicrotasks();
        final h = Harness(settings: settings);
        var notified = 0;
        h.controller.addListener(() => notified++);
        // Read before a trip's first announcement can come due.
        h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Turn left'));
        h.onRoute(async);
        expect(h.controller.muted, isTrue);
        expect(notified, greaterThan(0));
        expect(h.speaker.said, isEmpty);
        unawaited(h.controller.end());
        async.flushMicrotasks();
      });
    });

    test('muting set before the setting is read stands', () {
      FakeAsync().run((async) {
        final settings = SettingsStore.inMemory();
        unawaited(settings.set(navigationMuted, true));
        async.flushMicrotasks();
        final h = Harness(settings: settings);
        // Before the stored value is read.
        h.controller.setMuted(false);
        async.flushMicrotasks();
        expect(h.controller.muted, isFalse);
        expect(stored(async, settings), isFalse);
      });
    });
  });

  group('matching', () {
    const t0 = 1763000000000;
    NavLocation at(int second, {double lat = 42.5}) =>
        fakeFix(lat, 1.52, timestampMs: t0 + second * 1000);
    const road = MatchedPosition(
      lat: 42.5001,
      lng: 1.52,
      kind: MatchKind.matched,
      heading: 90,
    );

    test('matches a trip walked by wheelchair by wheelchair', () {
      fakeAsync((async, h) {
        h.start(async, mode: TravelMode.walking, wheelchair: true);
        h.fix(async, at(0));
        h.fix(async, at(1));
        final (mode, _, :wheelchair) = h.matcher.asked.last;
        expect(mode, NavigationMode.walking);
        expect(wheelchair, isTrue);
        // And not the next trip, on foot.
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.controller.wheelchair, isFalse);
        h.start(async, mode: TravelMode.walking);
        h.fix(async, at(0));
        h.fix(async, at(1));
        expect(h.matcher.asked.last.wheelchair, isFalse);
      });
    });

    test('matches each fix with the window before it, for the session', () {
      fakeAsync((async, h) {
        h.start(async, mode: TravelMode.walking);
        h.fix(async, at(0));
        expect(h.state, NavigationState.onRoute);
        // The fix the session starts from isn't matched.
        expect(h.matcher.asked, isEmpty);

        h.matcher.answer = road;
        h.fix(async, at(1));
        h.fix(async, at(2));
        final (mode, fixes, :wheelchair) = h.matcher.asked.last;
        expect(mode, NavigationMode.walking);
        expect(wheelchair, isFalse);
        // The fix it started from too.
        expect(fixes, [at(0), at(1), at(2)]);
        expect(h.session.fixes.last, at(2));
        expect(h.session.matches.last, road);

        // No match goes to the session as none.
        h.matcher.answer = null;
        h.fix(async, at(3));
        expect(h.session.matches.last, isNull);
      });
    });

    test('the window keeps the approach and every recent fix', () {
      final window = MatchWindow();
      for (var s = 0; s < 310; s++) {
        window.add(at(s));
      }
      expect(window.fixes, [
        for (var s = 10; s < 290; s += 5) at(s),
        for (var s = 290; s < 310; s++) at(s),
      ]);
      window.add(at(310));
      expect(window.fixes.first, at(15));
      expect(window.fixes, hasLength(76));

      window.add(at(321));
      expect(window.fixes, [at(321)]);
      window.add(at(331));
      expect(window.fixes, [at(321), at(331)]);
    });

    test('irregular arrivals keep the first fix in each older interval', () {
      final window = MatchWindow();
      for (final s in [2, 4, 5, 9, 12, 20, 24, 25, 26, 29]) {
        window.add(at(s));
      }
      expect(window.fixes, [
        for (final s in [2, 5, 12, 20, 24, 25, 26, 29]) at(s),
      ]);
    });

    test('a burst cannot exceed the match limit', () {
      final window = MatchWindow();
      for (var i = 0; i <= maxMatchFixes; i++) {
        window.add(fakeFix(42.5, 1.52, timestampMs: t0 + i));
      }
      expect(window.fixes, hasLength(maxMatchFixes));
      expect(window.fixes.first.timestampMs.toInt(), t0 + 1);
    });

    test('a fix replaced before it was handled is still in the window', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        final session = h.session;
        session.hold = Completer();
        h.fix(async, at(1));
        h.fix(async, at(2));
        h.fix(async, at(3));
        session.hold!.complete();
        session.hold = null;
        async.flushMicrotasks();
        expect(h.matcher.asked.last.$2.last, at(3));
        expect(h.matcher.asked.last.$2, contains(at(2)));
      });
    });

    test('a new route starts from where navigation put you', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        final raw = at(1, lat: 42.49);
        final matched = fakeFix(42.4901, 1.5201, course: 90);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          location: raw,
          effective: matched,
          matched: true,
        );
        h.fix(async, raw);
        async.elapse(offRouteHold);
        expect(h.state, NavigationState.rerouting);
        expect(h.routes.rerouted.single.from, const LngLat(1.5201, 42.4901));
        expect(h.session.rerouteFrom.single, matched);
      });
    });
  });

  test("transit can't be navigated, and a second start is refused", () {
    fakeAsync((async, h) {
      expect(
        () => h.controller.start(
          route: h.route,
          mode: TravelMode.transit,
          wheelchair: false,
        ),
        throwsArgumentError,
      );
      expect(h.state, NavigationState.idle);
      h.start(async);
      expect(
        () => h.controller.start(
          route: h.route,
          mode: TravelMode.driving,
          wheelchair: false,
        ),
        throwsStateError,
      );
    });
  });

  group('recording', () {
    test('recording ends after the arrival announcement', () {
      final recorder = FakeSessionRecorder();
      fakeAsync(
        (async, h) {
          h.sessions.start = fakeUpdate(spoken: fakeSpoken('a', 'Head north'));
          h.start(async);
          h.fix(async, fakeFix(42.5, 1.52, timestampMs: 1000));
          expect(h.state, NavigationState.onRoute);

          h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
          h.fix(async, fakeFix(42.49, 1.50, timestampMs: 2000));
          expect(h.state, NavigationState.offRoute);
          async.elapse(offRouteHold);
          expect(h.state, NavigationState.rerouting);
          h.fix(async, fakeFix(42.48, 1.49, timestampMs: 2500));

          h.session.next = fakeUpdate(spoken: fakeSpoken('b', 'Turn left'));
          h.routes.rerouted.single.answer.complete(newRoute());
          async.flushMicrotasks();
          expect(h.state, NavigationState.onRoute);

          h.session.next = fakeUpdate(
            status: TripStatus.complete,
            spoken: fakeSpoken('z', 'Arrived'),
          );
          h.fix(async, fakeFix(42.51, 1.53, timestampMs: 3000));
          expect(h.state, NavigationState.arrived);
          expect(recorder.recording, isFalse);
          expect(h.location.listening, isFalse);
          expect(
            h.controller.lastFixAt,
            DateTime.fromMillisecondsSinceEpoch(3000),
          );

          unawaited(h.controller.end());
          async.flushMicrotasks();
          expect(recorder.calls, [
            'start driving',
            'command start',
            'text info dart navigation: use off-route estimate: on',
            'state idle>acquiring',
            'fix 1000',
            'state acquiring>onRoute',
            'spoken Head north',
            'fix 2000',
            'state onRoute>offRoute',
            'text info dart navigation: rerouting earcon',
            'reroute 42.49,1.5',
            'state offRoute>rerouting',
            'fix 2500',
            'state rerouting>onRoute',
            'spoken Turn left',
            'fix 3000',
            'state onRoute>arrived',
            'spoken Arrived',
            'command end',
            'end',
          ]);
        },
        language: 'en-GB',
        recorder: recorder,
      );
    });

    test('ending before arrival records the return to idle once', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.onRoute(async);
        recorder.calls.clear();
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(recorder.calls, ['command end', 'state onRoute>idle', 'end']);
        expect(recorder.recording, isFalse);
      }, recorder: recorder);
    });

    test('starts with the trip\'s mode, by wheelchair only when walked', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.start(async, mode: TravelMode.walking, wheelchair: true);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        h.start(async, mode: TravelMode.cycling, wheelchair: true);
        expect(recorder.calls.where((call) => call.startsWith('start')), [
          'start walking wheelchair',
          'start cycling',
        ]);
      }, recorder: recorder);
    });

    test('records every fix, even those replaced before they are handled', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.onRoute(async);
        h.session.hold = Completer();
        for (final at in [5000, 6000, 7000]) {
          h.fix(async, fakeFix(42.5, 1.52, timestampMs: at));
        }
        h.session.hold!.complete();
        async.flushMicrotasks();
        expect(recorder.fixes.map((f) => f.fixId), [1, 2, 3, 4]);
        expect(h.sessions.started.single.$3.fixId, 1);
        expect(h.session.fixes.map((f) => f.fixId), [2, 4]);
        expect(recorder.calls.where((call) => call.startsWith('fix')).skip(1), [
          'fix 5000',
          'fix 6000',
          'fix 7000',
        ]);
      }, recorder: recorder);
    });

    test("records why fixes stopped, by the problem's name", () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.onRoute(async);
        h.location.fail(const NavigationLocationError(LocationProblem.denied));
        async.flushMicrotasks();
        h.location.fail(StateError('broken'));
        async.flushMicrotasks();
        expect(recorder.calls.where((call) => call.startsWith('problem')), [
          'problem denied',
          'problem failed',
        ]);
      }, recorder: recorder);
    });

    test('records muting and unmuting during a trip, and not outside one', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        async.flushMicrotasks();
        h.controller.setMuted(true);
        h.controller.setMuted(false);
        expect(recorder.calls, isEmpty);

        h.onRoute(async);
        recorder.calls.clear();
        h.controller.setMuted(true);
        // No change, so nothing recorded.
        h.controller.setMuted(true);
        h.controller.setMuted(false);
        expect(recorder.calls, ['command mute', 'command unmute']);

        unawaited(h.controller.end());
        async.flushMicrotasks();
        recorder.calls.clear();
        h.controller.setMuted(true);
        expect(recorder.calls, isEmpty);
      }, recorder: recorder);
    });

    test('records resuming location during a trip, and not outside one', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        unawaited(h.controller.resumeLocation());
        async.flushMicrotasks();
        expect(recorder.calls, isEmpty);

        h.onRoute(async);
        recorder.calls.clear();
        unawaited(h.controller.resumeLocation());
        async.flushMicrotasks();
        expect(recorder.calls, ['command resumeLocation']);
      }, recorder: recorder);
    });

    test('records a failed new route going back off the route', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.rerouting(async);
        recorder.calls.clear();
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        expect(h.state, NavigationState.offRoute);
        expect(recorder.calls, ['state rerouting>offRoute']);

        // And the next try is recorded too.
        async.elapse(rerouteBackoff);
        expect(recorder.calls, [
          'state rerouting>offRoute',
          'reroute 42.5,1.52',
          'state offRoute>rerouting',
        ]);
      }, recorder: recorder);
    });

    test('free drive records nothing', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.controller.setFreeDrive(true);
        h.fix(async);
        h.controller.setFreeDrive(false);
        async.flushMicrotasks();
        expect(recorder.calls, isEmpty);
      }, recorder: recorder);
    });
  });

  group('route context', () {
    test(
      'a delayed lookup starts without context from the latest good fix',
      () {
        fakeAsync((async, h) {
          final late = FakeRouteContext();
          h.matcher.context = late;
          h.matcher.contextHold = Completer();
          h.start(async);
          h.fix(async);
          final newer = fakeFix(42.501, 1.52);
          h.fix(async, newer);
          h.fix(async, fakeFix(42.6, 1.52, accuracy: acquiringAccuracy + 1));
          async.elapse(routeContextTimeout);
          expect(h.state, NavigationState.onRoute);
          expect(h.sessions.started.single.$3, same(newer));
          expect(h.sessions.contexts.single, isNull);
          expect(h.session.fixes, isEmpty);
          h.matcher.contextHold!.complete();
          async.flushMicrotasks();
          expect(late.isDisposed, isTrue);
          expect(h.sessions.started, hasLength(1));
        });
      },
    );

    test('a poor pending fix does not replace the good start fix', () {
      fakeAsync((async, h) {
        h.matcher.contextHold = Completer();
        h.start(async);
        final good = fakeFix(42.501, 1.52);
        h.fix(async, good);
        h.fix(async, fakeFix(42.6, 1.52, accuracy: acquiringAccuracy + 1));
        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.sessions.started.single.$3, same(good));
      });
    });

    test('a reroute times out and disposes late context', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        final late = FakeRouteContext();
        h.matcher.context = late;
        h.matcher.contextHold = Completer();
        h.session.next = fakeUpdate();
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        async.elapse(routeContextTimeout);
        expect(h.state, NavigationState.onRoute);
        expect(h.session.replacedContexts.single, isNull);
        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(late.isDisposed, isTrue);
        expect(h.session.replaced, hasLength(1));
      });
    });

    test('the replacement consumes its origin and drops the older match', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.rerouting(async);
        h.matcher.contextHold = Completer();
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        h.matcher.matchHold = Completer();
        h.fix(async, fakeFix(42.51, 1.53));
        h.fix(async, fakeFix(42.52, 1.54));
        h.session.next = fakeUpdate();
        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.session.replaced.single.$2.fixId, 4);
        expect(h.session.fixes.map((f) => f.fixId), [2]);
        h.fix(async, fakeFix(42.53, 1.55));
        h.matcher.matchHold!.complete();
        async.flushMicrotasks();
        expect(h.session.fixes.map((f) => f.fixId), [2, 5]);
        expect(recorder.fixes.map((f) => f.fixId), [1, 2, 3, 4, 5]);
      }, recorder: recorder);
    });

    test('is asked for once, before the session starts, and handed to it', () {
      fakeAsync((async, h) {
        final context = FakeRouteContext();
        h.matcher.context = context;
        h.matcher.contextHold = Completer();
        h.start(async, mode: TravelMode.walking, wheelchair: true);
        expect(h.matcher.contextsAsked, isEmpty);
        h.fix(async);
        // Asked for the trip's route, as its fixes are matched, and the start waits.
        final (route, mode, :wheelchair) = h.matcher.contextsAsked.single;
        expect(route, same(h.route.navigable));
        expect(mode, NavigationMode.walking);
        expect(wheelchair, isTrue);
        expect(h.sessions.started, isEmpty);
        expect(h.state, NavigationState.acquiring);

        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.sessions.started, hasLength(1));
        expect(h.sessions.contexts.single, same(context));
        expect(context.isDisposed, isFalse);
        h.fix(async);
        expect(h.matcher.contextsAsked, hasLength(1));
      });
    });

    for (final (name, area, warnings) in [
      ('no offline area', () async => null, 0),
      (
        'a router with none for the route',
        () async => _area(_ContextRouter()),
        0,
      ),
      (
        'a router that throws',
        () async => _area(_ContextRouter(error: StateError('broken tiles'))),
        1,
      ),
    ]) {
      test('$name: the session starts without one, as it would', () {
        final recorder = FakeSessionRecorder();
        fakeAsync(
          (async, h) {
            h.start(async);
            final fix = fakeFix(42.5, 1.52);
            h.fix(async, fix);
            expect(h.state, NavigationState.onRoute);
            final (route, mode, from) = h.sessions.started.single;
            expect(route, same(h.route.navigable));
            expect(mode, NavigationMode.driving);
            expect(from, recorder.fixes.single);
            expect(from.fixId, 1);
            expect((from.lat, from.lng), (fix.lat, fix.lng));
            expect(h.sessions.contexts.single, isNull);
            expect(
              recorder.calls.where((call) => call.startsWith('text warning')),
              List.filled(
                warnings,
                'text warning dart navigation: route context: '
                'Bad state: broken tiles',
              ),
            );
          },
          recorder: recorder,
          roadMatcher: () => OfflineRoadMatcher(area),
        );
      });
    }

    test('a stop while it is asked for starts nothing', () {
      fakeAsync((async, h) {
        final context = FakeRouteContext();
        h.matcher.context = context;
        h.matcher.contextHold = Completer();
        h.start(async);
        h.fix(async);
        expect(h.matcher.contextsAsked, hasLength(1));
        unawaited(h.controller.end());
        async.flushMicrotasks();
        // And another trip starts before the answer comes.
        h.start(async);
        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.sessions.started, isEmpty);
        expect(h.state, NavigationState.acquiring);
        expect(context.isDisposed, isTrue);
        // The new trip asks for its own.
        final next = FakeRouteContext();
        h.matcher.context = next;
        h.fix(async);
        expect(h.matcher.contextsAsked, hasLength(2));
        expect(h.sessions.contexts.single, same(next));
      });
    });

    test('a new route is handed over with its own', () {
      fakeAsync((async, h) {
        final first = FakeRouteContext();
        h.matcher.context = first;
        h.rerouting(async);
        expect(h.sessions.contexts.single, same(first));

        final second = FakeRouteContext(5);
        h.matcher.context = second;
        h.matcher.contextHold = Completer();
        final route = newRoute();
        h.session.next = fakeUpdate();
        h.routes.rerouted.single.answer.complete(route);
        async.flushMicrotasks();
        // Asked for the new route's, and the new route waits for it.
        expect(h.matcher.contextsAsked, hasLength(2));
        expect(h.matcher.contextsAsked.last.$1, same(route.navigable));
        expect(h.session.replaced, isEmpty);
        expect(h.state, NavigationState.rerouting);

        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.controller.route, same(route));
        expect(h.session.replaced.single.$1, same(route.navigable));
        expect(h.session.replacedContexts.single, same(second));
      });
    });

    test('a new route whose context fails goes without one', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        h.rerouting(async);
        h.matcher.contextError = StateError('broken tiles');
        h.session.next = fakeUpdate();
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.state, NavigationState.onRoute);
        expect(h.session.replaced, hasLength(1));
        expect(h.session.replacedContexts.single, isNull);
        expect(h.controller.rerouteFailure, isNull);
        expect(
          recorder.calls.where((call) => call.startsWith('text warning')),
          [
            'text warning dart navigation: route context: Bad state: broken tiles',
          ],
        );
      }, recorder: recorder);
    });

    test('a stop while the new route\'s is asked for replaces nothing', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        final session = h.session;
        final context = FakeRouteContext();
        h.matcher.context = context;
        h.matcher.contextHold = Completer();
        h.routes.rerouted.single.answer.complete(newRoute());
        async.flushMicrotasks();
        expect(h.matcher.contextsAsked, hasLength(2));
        unawaited(h.controller.end());
        async.flushMicrotasks();
        h.matcher.contextHold!.complete();
        async.flushMicrotasks();
        expect(h.state, NavigationState.idle);
        expect(session.replaced, isEmpty);
        expect(session.disposed, isTrue);
        expect(context.isDisposed, isTrue);
        expect(h.sessions.started, hasLength(1));
      });
    });
  });
  group('off-route detection', () {
    /// Turns developer mode and the setting on or off, and lets the controller hear.
    void detection(
      FakeAsync async,
      Harness h, {
      required bool developer,
      required bool on,
    }) {
      unawaited(h.settings.set(developerMode, developer));
      unawaited(h.settings.set(useOffRouteEstimate, on));
      async.flushMicrotasks();
    }

    test('confirmation during a distance hold reroutes immediately', () {
      fakeAsync((async, h) {
        detection(async, h, developer: true, on: false);
        h.onRoute(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(const Duration(milliseconds: 500));
        detection(async, h, developer: true, on: true);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          decidedByEstimate: true,
        );
        h.fix(async);
        expect(h.state, NavigationState.rerouting);
        expect(h.routes.rerouted, hasLength(1));
        async.elapse(offRouteHold);
        expect(h.routes.rerouted, hasLength(1));
      });
    });

    test('confirmation cannot shorten a failed reroute retry delay', () {
      fakeAsync((async, h) {
        h.rerouting(async);
        h.routes.rerouted.single.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        async.elapse(rerouteBackoff);
        h.routes.rerouted.last.answer.completeError(const NoOfflineArea());
        async.flushMicrotasks();
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          decidedByEstimate: true,
        );
        h.fix(async);
        async.elapse(rerouteBackoff * 2 - const Duration(milliseconds: 1));
        expect(h.routes.rerouted, hasLength(2));
        async.elapse(const Duration(milliseconds: 1));
        expect(h.routes.rerouted, hasLength(3));
      });
    });

    test('off the route by the estimate, a new route is asked for at once', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.session.next = fakeUpdate(
          deviation: NavDeviation.offRoute,
          decidedByEstimate: true,
        );
        h.fix(async);
        expect(h.state, NavigationState.rerouting);
        expect(h.routes.rerouted, hasLength(1));
      });
    });

    test('off the route by the distance, the hold is waited out', () {
      fakeAsync((async, h) {
        h.onRoute(async);
        h.session.next = fakeUpdate(deviation: NavDeviation.offRoute);
        h.fix(async);
        async.elapse(offRouteHold - const Duration(milliseconds: 1));
        expect(h.state, NavigationState.offRoute);
        expect(h.routes.rerouted, isEmpty);
        async.elapse(const Duration(milliseconds: 1));
        expect(h.state, NavigationState.rerouting);
      });
    });

    test(
      'off the route by the estimate, the least time between reroutes holds',
      () {
        fakeAsync((async, h) {
          h.onRoute(async);
          final off = fakeUpdate(
            deviation: NavDeviation.offRoute,
            decidedByEstimate: true,
          );
          h.session.next = off;
          h.fix(async);
          expect(h.state, NavigationState.rerouting);
          h.session.next = fakeUpdate();
          h.routes.rerouted.single.answer.complete(newRoute());
          async.flushMicrotasks();
          expect(h.state, NavigationState.onRoute);

          // As in a recorded trip, the replacement is already off two
          // seconds after the request. Don't interrupt with a second cue.
          const elapsed = Duration(seconds: 2);
          const tick = Duration(milliseconds: 1);
          async.elapse(elapsed);
          h.session.next = off;
          h.fix(async);
          expect(h.state, NavigationState.offRoute);
          expect(h.routes.rerouted, hasLength(1));
          async.elapse(minRerouteInterval - elapsed - tick);
          expect(h.routes.rerouted, hasLength(1));
          expect(h.speaker.log, ['(stop)', '(earcon)', '(stop)']);
          async.elapse(tick);
          expect(h.speaker.log, ['(stop)', '(earcon)', '(stop)', '(earcon)']);
          expect(h.state, NavigationState.rerouting);
          expect(h.routes.rerouted, hasLength(2));
        });
      },
    );

    test(
      'the session uses the estimate by default, even before settings load',
      () {
        final recorder = FakeSessionRecorder();
        fakeAsync((async, h) {
          h.onRoute(async);
          expect(h.sessions.estimateDecides, [true]);
          expect(h.session.estimateDecides, isEmpty);
          expect(recorder.calls.where((call) => call.startsWith('text')), [
            'text info dart navigation: use off-route estimate: on',
          ]);
        }, recorder: recorder);
      },
    );

    test('only developer mode honors a stored opt-out at session start', () {
      fakeAsync((async, h) {
        detection(async, h, developer: false, on: false);
        h.onRoute(async);
        unawaited(h.controller.end());
        async.flushMicrotasks();

        unawaited(h.settings.set(developerMode, true));
        async.flushMicrotasks();
        h.onRoute(async);
        expect(h.sessions.estimateDecides, [true, false]);
        for (final session in h.sessions.sessions) {
          expect(session.estimateDecides, isEmpty);
        }
      });
    });

    test(
      'a change while the trip is starting reaches the session as it starts',
      () {
        fakeAsync((async, h) {
          h.matcher.contextHold = Completer();
          h.start(async);
          h.fix(async);
          expect(h.sessions.started, isEmpty);
          detection(async, h, developer: true, on: false);
          h.matcher.contextHold!.complete();
          async.flushMicrotasks();
          expect(h.state, NavigationState.onRoute);
          expect(h.sessions.estimateDecides, [false]);
        });
      },
    );

    test(
      'a change during the trip reaches the session, one call at a time',
      () {
        final recorder = FakeSessionRecorder();
        fakeAsync((async, h) {
          // Outside a trip, nothing is told or recorded.
          detection(async, h, developer: true, on: false);
          detection(async, h, developer: true, on: true);
          expect(recorder.calls, isEmpty);

          h.onRoute(async);
          recorder.calls.clear();
          h.session.hold = Completer();
          h.fix(async);
          detection(async, h, developer: true, on: false);
          // Leaving developer mode restores the default.
          unawaited(h.settings.set(developerMode, false));
          async.flushMicrotasks();
          expect(h.session.estimateDecides, isEmpty);
          h.session.hold!.complete();
          async.flushMicrotasks();
          expect(h.session.estimateDecides, [false, true]);
          expect(h.session.mostInFlight, 1);
          expect(recorder.calls.where((call) => call.startsWith('text')), [
            'text info dart navigation: use off-route estimate: off',
            'text info dart navigation: use off-route estimate: on',
          ]);
          // No change, nothing told.
          unawaited(h.settings.set(useOffRouteEstimate, true));
          async.flushMicrotasks();
          expect(h.session.estimateDecides, [false, true]);
        }, recorder: recorder);
      },
    );

    test('a developer opt-out is recorded at trip start', () {
      final recorder = FakeSessionRecorder();
      fakeAsync((async, h) {
        detection(async, h, developer: true, on: false);
        h.start(async);
        expect(recorder.calls.take(3), [
          'start driving',
          'command start',
          'text info dart navigation: use off-route estimate: off',
        ]);
      }, recorder: recorder);
    });
  });
}

/// An offline area whose router is [router].
OfflineArea _area(OfflineRouter router) => OfflineArea(
  routing: '/nonexistent/routing/r',
  openRouter: () async => router,
);

/// A router that matches nothing and gives no context for any route, or throws [error]
/// when asked for one.
class _ContextRouter implements OfflineRouter {
  _ContextRouter({this.error});

  final Object? error;

  @override
  bool isDisposed = false;

  @override
  void dispose() => isDisposed = true;

  @override
  Future<RouteContext?> routeContext({
    required NavigableRoute route,
    required NavigationMode mode,
    required bool wheelchair,
  }) async {
    if (error case final error?) throw error;
    return null;
  }

  @override
  Future<FreeDriveMatch?> matchFreeDrive({
    required List<NavLocation> fixes,
  }) async => null;

  @override
  Future<MatchedPosition?> matchPosition({
    required NavigationMode mode,
    required bool wheelchair,
    required List<NavLocation> fixes,
  }) async => null;

  @override
  void setTraffic({required TrafficPriors priors}) =>
      throw UnimplementedError();

  @override
  void clearTraffic() => throw UnimplementedError();

  // Navigation only matches and reads routes.
  @override
  Future<void> refreshTiles() => throw UnimplementedError();

  @override
  Future<RouterResponse> route({required List<int> body}) =>
      throw UnimplementedError();

  @override
  Future<RouterResponse> traceAttributes({required List<int> body}) =>
      throw UnimplementedError();

  @override
  Future<RouterResponse> traceRoute({required List<int> body}) =>
      throw UnimplementedError();
}
