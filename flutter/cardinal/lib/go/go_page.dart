/// Go mode's screen: the trip go mode follows, live.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart' show DirectionsPoint;
import 'package:sparkle/sparkle.dart' show SparkleMapController;

import '../directions/connections.dart';
import '../directions/format.dart';
import '../directions/route_source.dart';
import '../directions/transit_details.dart';
import '../directions/transit_plan.dart';
import '../directions/transit_sheet.dart';
import '../map/map.dart';
import '../map/map_cover.dart';
import '../map/route_layer.dart';
import '../navigation/navigation_controller.dart';
import '../navigation/navigation_scope.dart';
import '../routes.dart';
import '../saved/saved_feedback.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../units.dart';
import 'go_controller.dart';
import 'go_directions.dart';
import 'go_hero.dart';
import 'go_prompts.dart';
import 'go_scope.dart';

/// Go mode's screen, as a sheet page of its own: at its top the hero ([GoHero]), held
/// in view as the itinerary scrolls under it; under it the itinerary, live
/// ([JourneyItinerary.progress]); once arrived, the
/// journey as it was taken ([JourneySummary]). The map draws the journey, every leg in
/// its own color, and the camera on the leg the rider is on.
///
/// | In | When | Then |
/// |---|---|---|
/// | opening, go mode running | | the sheet a little over half up (or as far as the content goes), the itinerary from the leg the rider is on |
/// | opening, go mode idle (restored) | | back at once |
/// | any | the sheet lowered | the hero alone |
/// | any | a finger down anywhere in the window | go mode held ([GoController.hold]) until no finger is |
/// | any | End, or Done once arrived | go mode ended, and the screen goes back |
/// | any | go mode ends otherwise (5 min after arriving) | the screen goes back, once it's uncovered if turn-by-turn is over it |
/// | on the streets | Directions on the row of the leg they're on | turn-by-turn for it, from where the rider is (the leg's start without a fix go mode's rules would read) to its end, over this screen |
/// | waiting, or on the way to a ride | I'm on board | riding it ([GoController.onBoard]) |
/// | riding | I got off | off at its stop ([GoController.gotOff]) |
/// | riding, "On the 44?" | Change | the lines that left the stop; one picked is the ride's ([GoController.correctLine]) |
/// | riding, other lines left the stop then ([GoController.lineChoices]) | Change line on the ride's row, for the whole ride | the same lines and the same sheet as Change on the card, re-timed with Undo |
/// | any but arrived | a ride's departure picked | the trip re-timed ([GoController.select]), told with Undo |
/// | the plan broke, as the line under the bar says | Re-plan there | planned again from where the rider is ([GoController.replan]); the plan shown meanwhile |
///
/// There's no Re-plan otherwise: planned again early, a trip that works is lost, and
/// late, there's nothing in it over ending go mode and planning anew. Changing the
/// trip is picking another departure, or Change line.
class GoPage extends StatefulWidget {
  const GoPage({super.key});

  @override
  State<GoPage> createState() => _GoPageState();
}

class _GoPageState extends State<GoPage> {
  /// Lowered, the hero alone; from there up the sheet rests wherever it's let go.
  static const _lower = SheetAnchor.footer();
  static const _range = SheetRange(
    _lower,
    SheetAnchor.full(),
    carriesIntoScroll: true,
  );
  static const _hero = 'go-hero';

  /// The end of the content, which the sheet first opens to show, no higher than
  /// [_opening] of the way up: a little over half, as the mocks have it.
  static const _bottom = #goEnd;
  static const _opening = 0.55;

  /// How often the countdowns are shown again.
  static const _tick = Duration(seconds: 15);

  GoController? _controller;
  GoDirections? _directionsOf;
  Timer? _clock;
  bool _leaving = false;

  /// The fingers down anywhere in the window, and go mode's hold while any is.
  final _pointers = <int>{};
  VoidCallback? _release;

  /// The leg the camera was last put on, with the state, so it moves only as they
  /// change.
  (GoState, int?)? _framed;

  /// The street leg whose turn-by-turn is being routed, by its index.
  int? _routing;

  /// The app's `unitSystem` setting.
  UnitSystem _units = UnitSystem.locale;
  StreamSubscription<UnitSystem>? _watchUnits;

  @override
  void initState() {
    super.initState();
    _clock = Timer.periodic(_tick, (_) {
      if (mounted) setState(() {});
    });
    GestureBinding.instance.pointerRouter.addGlobalRoute(_pointer);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Told as the page is covered and uncovered.
    final current = ModalRoute.of(context)?.isCurrent ?? true;
    if (_controller case final controller?) {
      // Uncovered, as turn-by-turn closes, with go mode ended under it: left now.
      if (current && controller.state == GoState.idle) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && controller.state == GoState.idle) _leave();
        });
      }
      return;
    }
    _map = MapScope.of(context);
    if (pageKeyOf(context) case final page?) {
      _cover = MapCover(
        router: GoRouter.of(context),
        page: page,
        // Turn-by-turn over it draws its route over the journey.
        own: (location, {required at}) => location.startsWith('$at/'),
        onChanged: _coverChanged,
      );
    }
    final scope = GoScope.of(context);
    final controller = _controller = scope.controller..addListener(_changed);
    _directionsOf = scope.directions..asked.addListener(_asked);
    _watchUnits = StoreScope.of(context).settings
        .watch(unitSystem)
        .listen((units) {
          if (mounted && units != _units) setState(() => _units = units);
        });
    // After the frame: the map is drawn on, and the page may leave.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (controller.state == GoState.idle) {
        _leave();
      } else {
        _draw();
        _asked();
      }
    });
  }

  /// The map drawn on, for the layers to be cleared as the screen closes.
  SparkleMapController? _map;

  /// Whether a page that isn't this screen's own covers it ([MapCover]): its own is
  /// turn-by-turn, which draws its route over the journey. Null until its page is known.
  MapCover? _cover;
  bool get _covered => _cover?.covered ?? false;

  /// Covered, as by a place opened over it: the journey and pin are cleared, the map
  /// the page on top's. Uncovered: drawn again, the camera back on the rider's leg.
  void _coverChanged() {
    if (!mounted) return;
    if (_covered) {
      if (_map case final map?) {
        clearOwnLayers(map, const [routeSource, transitSource], owner: this);
      }
    } else {
      _framed = null;
      _draw();
    }
  }

  @override
  void dispose() {
    _cover?.dispose();
    if (_map case final map?) {
      clearOwnLayers(map, const [routeSource, transitSource], owner: this);
    }
    GestureBinding.instance.pointerRouter.removeGlobalRoute(_pointer);
    _release?.call();
    _clock?.cancel();
    unawaited(_watchUnits?.cancel());
    _controller?.removeListener(_changed);
    _directionsOf?.asked.removeListener(_asked);
    super.dispose();
  }

  void _pointer(PointerEvent event) {
    if (event is PointerDownEvent) {
      _pointers.add(event.pointer);
      _release ??= _controller?.hold();
    } else if (event is PointerUpEvent || event is PointerCancelEvent) {
      _pointers.remove(event.pointer);
      if (_pointers.isNotEmpty) return;
      final release = _release;
      _release = null;
      release?.call();
    }
  }

  void _changed() {
    if (!mounted) return;
    if (_controller!.state == GoState.idle) {
      _leave();
      return;
    }
    setState(() {});
    _draw();
  }

  /// Back to what's under this screen, once, if it's the page showing; if it's
  /// covered, as by turn-by-turn, once it's uncovered ([didChangeDependencies]).
  void _leave() {
    if (_leaving || !(ModalRoute.of(context)?.isCurrent ?? true)) return;
    _leaving = true;
    context.canPop() ? context.pop() : context.go('/');
  }

  /// The leg the map and the itinerary make the rider's: see [ItineraryProgress.leg].
  int _currentLeg(GoController go) {
    final chain = go.chain!;
    final legs = chain.journey.legs;
    final ride = go.ride;
    return switch (go.state) {
      GoState.arrived || GoState.idle => legs.length,
      _ =>
        go.leg ??
            (ride == null
                ? legs.length - 1
                : legs.indexOf(chain.rides[ride].ride)),
    };
  }

  /// Draws the journey on the map, every leg in its own color, with the destination's
  /// pin, and puts the camera on the rider's leg as the state or the leg changes. The
  /// layers are this screen's alone while it's open, turn-by-turn over it included,
  /// which draws its route over the journey; it clears them as it closes.
  void _draw() {
    final go = _controller!;
    final chain = go.chain;
    final map = _map;
    if (chain == null || map == null || _covered) return;
    final legs = chain.journey.legs;
    final current = _currentLeg(go);
    drawLayer(
      map,
      routeSource,
      routesGeoJson(
        const [],
        selected: 0,
        destination: go.destination,
        dark: Theme.of(context).brightness == Brightness.dark,
      ),
      owner: this,
    );
    drawLayer(
      map,
      transitSource,
      journeyGeoJson(
        chain.journey,
        rides: {
          for (final (i, choice) in chain.rides.indexed)
            if (choice.legTaken(go.fetched.elementAtOrNull(i)) case final taken?
                when !identical(taken, choice.ride))
              legs.indexOf(choice.ride): (
                shape: taken.shape,
                route: taken.route,
                stops: taken.stops,
              ),
        },
      ),
      owner: this,
    );
    // Setting off frames nothing new: the same leg, on the way to the same stop.
    final framed = (
      go.state == GoState.waitingToLeave ? GoState.transferring : go.state,
      current,
    );
    if (_framed == framed) return;
    _framed = framed;
    final points = [
      if (current < legs.length) ...legs[current].shape,
      if (go.lastFix case final fix?)
        DirectionsPoint(lat: fix.lat, lng: fix.lng),
    ];
    if (points.isEmpty) return;
    var west = double.infinity, south = double.infinity;
    var east = -double.infinity, north = -double.infinity;
    for (final p in points) {
      west = math.min(west, p.lng);
      south = math.min(south, p.lat);
      east = math.max(east, p.lng);
      north = math.max(north, p.lat);
    }
    map.setSubject(
      west: west,
      south: south,
      east: east,
      north: north,
      maxZoom: 17,
      margin: 48,
    );
  }

  Future<void> _end() async {
    await _controller!.end();
  }

  /// Turn-by-turn for street leg [index], from where the rider is, or the leg's start,
  /// to its end, over this screen ([GoDirections.start]); turn-by-turn already
  /// running is shown as it is.
  Future<void> _directions(int index) async {
    final go = _controller!;
    if (go.chain == null || _routing != null) return;
    final navigation = NavigationScope.of(context).controller;
    if (navigation.state != NavigationState.idle) {
      unawaited(context.push(goNavigationLocation));
      return;
    }
    setState(() => _routing = index);
    try {
      final started = await GoScope.of(context).directions.start(index);
      if (!mounted || !started) return;
      unawaited(context.push(goNavigationLocation));
    } on Object catch (e) {
      debugPrint('go: directions: $e');
      if (mounted) showSheetMessage(context, "Couldn't find the way there");
    } finally {
      if (mounted) setState(() => _routing = null);
    }
  }

  /// Opens the Directions asked for from outside this screen ([GoDirections.asked]),
  /// as its own Directions does.
  void _asked() {
    final asked = _directionsOf!.asked;
    final leg = asked.value;
    if (leg == null || !mounted) return;
    asked.value = null;
    unawaited(_directions(leg));
  }

  Future<void> _changeLine(LineCorrection card) async {
    final go = _controller!;
    final chain = go.chain;
    if (chain == null || card.ride >= chain.rides.length) return;
    final choice = chain.rides[card.ride];
    final picked = await showChangeLine(
      context,
      lines: card.candidates,
      assumed: card.assumed,
      stop: choice.ride.boarding.stop,
      alighting: choice.ride.alighting.stop,
      around: card.assumed.departure,
      utcOffset: choice.ride.boarding.utcOffset,
    );
    if (picked == null || !mounted) return;
    await go.correctLine(picked);
  }

  /// What the row of the legs done says of them, with the state: "Walked 6 min,
  /// then boarded at 3rd Ave & Pine St · 8:44 AM".
  String _summary(GoController go, int current) {
    final chain = go.chain!;
    final legs = chain.journey.legs;
    final offset = journeyUtcOffset(chain.journey);
    String at(DateTime t) => clock(context, t, utcOffset: offset);
    final riding = go.state == GoState.riding;
    final done = riding ? current : current - 1;
    final parts = <String>[];
    final last = done >= 0 ? legs[done] : null;
    switch (last) {
      case StreetLeg(:final mode, :final duration) when !riding:
        parts.add('${_did(mode)} ${formatDuration(duration.toDouble())}');
      case TransitLeg() when !riding:
        final choice = chain.forLeg(done);
        final stops = last.stops.skip(1).where((s) => !s.skipped).length;
        parts.addAll([
          'Rode the ${choice?.route?.name ?? 'vehicle'}',
          stops == 1 ? '1 stop' : '$stops stops',
          if (choice?.arrival case final arrival?) 'off at ${at(arrival)}',
        ]);
      default:
        break;
    }
    if (riding) {
      // Where the rider got on, the ride's top, folded with what came before it.
      final choice = chain.rides[go.ride!];
      final leg =
          choice.legTaken(go.fetched.elementAtOrNull(go.ride!)) ?? choice.ride;
      final before = current > 0 ? legs[current - 1] : null;
      final walked = before is StreetLeg && before.duration >= 30
          ? before
          : null;
      final boarded = walked == null
          ? 'Boarded at ${leg.boarding.stop.name}'
          : '${_did(walked.mode)} '
                '${formatDuration(walked.duration.toDouble())}, then boarded '
                'at ${leg.boarding.stop.name}';
      parts.add(boarded);
      // When the rider boarded, as go mode saw it; else when the departure left.
      if (go.boardedAt(go.ride!) ?? choice.departureTime case final leaves?) {
        parts.add(at(leaves));
      }
    } else if (go.state == GoState.waiting) {
      parts.add('at the stop');
    }
    return parts.isEmpty ? 'Done so far' : parts.join(' · ');
  }

  @override
  Widget build(BuildContext context) {
    final go = _controller!;
    final chain = go.chain;
    final units = _units.onDevice;
    final now = DirectionsScope.of(context).clock();
    if (chain == null) {
      return SheetContent(
        anchors: const [_lower],
        draggable: false,
        slivers: const [],
      );
    }
    final cupertino = isCupertinoOf(context);
    final current = _currentLeg(go);
    final hero = GoHero(
      controller: go,
      now: now,
      units: units,
      onEnd: () => unawaited(_end()),
      onChangeLine: (card) => unawaited(_changeLine(card)),
    );
    final Widget itinerary;
    if (go.state == GoState.arrived) {
      itinerary = SliverToBoxAdapter(
        child: JourneySummary(
          chain: chain,
          start: go.startName,
          destination: go.destinationName,
          arrived: go.arrivedAt ?? now,
        ),
      );
    } else {
      final metrics = GoHeroMetrics.of(context);
      final ride = go.ride;
      final riding = go.state == GoState.riding;
      Widget? action;
      if (riding) {
        final gotOff = GoButton(
          label: 'I got off',
          onPressed: go.gotOff,
          height: metrics.button,
          kind: GoButtonKind.outlined,
        );
        // Change line for the whole ride, as the card offers it while it shows.
        final choices = go.lineChoices;
        action = choices == null
            ? gotOff
            : Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  gotOff,
                  GoButton(
                    label: 'Change line',
                    onPressed: () => unawaited(_changeLine(choices)),
                    height: metrics.button,
                    kind: GoButtonKind.outlined,
                  ),
                ],
              );
      } else if (ride != null) {
        action = GoButton(
          label: "I'm on board",
          onPressed: go.onBoard,
          height: metrics.button,
          kind: GoButtonKind.outlined,
        );
      }
      itinerary = JourneyItinerary(
        chain: chain,
        fetched: go.fetched,
        onSelect: go.select,
        start: go.startName,
        destination: go.destinationName,
        units: units,
        access: go.access ?? TransitAccess.walking,
        now: now,
        progress: ItineraryProgress(
          leg: current,
          waiting: go.state == GoState.waiting,
          riding: riding,
          stopsLeft: riding ? go.stopsLeft : null,
          delay: riding ? go.measuredDelay : null,
          lateness: riding ? go.measuredLateness : null,
          summary: _summary(go, current),
          streetAction: (leg) => GoButton(
            label: 'Directions',
            icon: Icons.navigation,
            onPressed: _routing == null ? () => _directions(leg) : null,
            height: metrics.button,
            kind: GoButtonKind.tonal,
          ),
          action: action,
          gone: (r, d) => _gone(go, chain, r, d, now),
          left: go.left?.ride,
        ),
      );
    }
    return SheetContent(
      anchors: const [_lower],
      freeRanges: const [_range],
      initialSection: _bottom,
      initialMaxFraction: _opening,
      held: _hero,
      slivers: [
        SliverToBoxAdapter(
          child: SheetSlot(id: _hero, child: hero),
        ),
        if (!cupertino)
          const SliverToBoxAdapter(child: Divider(height: 1))
        else
          const SliverToBoxAdapter(child: SizedBox(height: 8)),
        if (cupertino)
          SliverPadding(
            padding: const EdgeInsets.symmetric(horizontal: 8),
            sliver: DecoratedSliver(
              decoration: BoxDecoration(
                color: groupedRowColor(context),
                borderRadius: BorderRadius.circular(20),
              ),
              sliver: itinerary,
            ),
          )
        else
          itinerary,
        if (cupertino) const SliverToBoxAdapter(child: SizedBox(height: 12)),
        const SliverToBoxAdapter(child: SheetSection(id: _bottom)),
      ],
    );
  }

  /// Whether departure [d] of ride [r] has left, as the itinerary marks it Left: a
  /// ride still to board, gone a full [missGrace] before [now]; the one it takes once
  /// go mode has it gone ([GoController.left]), its own vehicle not held at the stop.
  bool _gone(
    GoController go,
    ConnectionChain chain,
    int r,
    int d,
    DateTime now,
  ) {
    final ride = go.ride;
    if (ride == null || r < ride) return false;
    if (r == ride && go.state == GoState.riding) return false;
    final choice = chain.rides[r];
    if (choice.index == d) return go.left?.ride == r;
    return choice.departures[d].departure.add(missGrace).isBefore(now);
  }
}

/// "Walked", "Cycled" or "Went", for having gone on the streets by [mode].
String _did(String mode) => switch (mode) {
  'cycling' => 'Cycled',
  'wheelchair' => 'Went',
  _ => 'Walked',
};
