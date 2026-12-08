/// Go mode's bubble: over the app's sheet pages, the home map and turn-by-turn, though
/// not go mode's own screen, and under dialogs and Settings, it shows the one number
/// go mode is counting, and leads back to the screen.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoColors;
import 'package:flutter/gestures.dart';
import 'package:flutter/physics.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../directions/transit_details.dart' show RouteBadge, riderColor;
import '../directions/transit_sheet.dart' show streetIcon;
import '../directions/route_source.dart' show DirectionsScope;
import '../home/navigation_bar.dart' show AppNavigationBar;
import '../routes.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/haptics.dart';
import '../units.dart';
import 'go_controller.dart';
import 'go_start.dart';
import 'go_hero.dart';
import 'go_scope.dart';
import 'go_track.dart';

/// Which side of the window the bubble rests against, if either.
enum GoBubbleSide { left, right, free }

/// Where the bubble rests: against [side], or, [GoBubbleSide.free], with its middle at
/// [x] of the way across the room it has; and with its middle at [y] of the way down.
/// As fractions of the room, it stays put as the window's size changes.
@immutable
class GoBubblePlace {
  const GoBubblePlace(this.side, {this.x = 0.5, required this.y});

  final GoBubbleSide side;
  final double x;
  final double y;

  @override
  bool operator ==(Object other) =>
      other is GoBubblePlace &&
      other.side == side &&
      other.x == x &&
      other.y == y;

  @override
  int get hashCode => Object.hash(side, x, y);

  @override
  String toString() => 'GoBubblePlace(${side.name}, $x, $y)';
}

/// Where the bubble was last left, across trips: at first on the right, a little
/// above the middle, where the mocks have it, with room over it for the peek.
final goBubblePlace = Setting<GoBubblePlace>(
  'go.bubblePlace',
  const GoBubblePlace(GoBubbleSide.right, y: 0.42),
  encode: (p) => {'side': p.side.name, 'x': p.x, 'y': p.y},
  decode: (json) {
    final map = json! as Map<String, Object?>;
    return GoBubblePlace(
      GoBubbleSide.values.byName(map['side']! as String),
      x: (map['x']! as num).toDouble().clamp(0.0, 1.0),
      y: (map['y']! as num).toDouble().clamp(0.0, 1.0),
    );
  },
);

/// Whether the bubble's tooltip, "Tap to return. Hold to peek.", has been shown.
final goBubbleTipShown = Setting.flag('go.bubbleTipShown', false);

/// The bubble's face: what go mode is counting, and the ring around it filling toward
/// the next state, as the bar on go mode's screen has it ([GoTrack.progress]).
///
/// | Go mode | Face |
/// |---|---|
/// | waiting to leave | two lines, centred, as transferring's: "Leave" and the minutes until it's time to leave; the ride's badge and the minutes until it leaves, live when real-time. The ring fills toward the time to leave |
/// | transferring to a ride | two lines, centred: the walk's glyph (the bike's when cycling) and the minutes of it left; the ride's badge and the minutes until it leaves, live when real-time |
/// | transferring to the destination | the walk's glyph, the minutes to arrival, a flag |
/// | waiting | the ride's badge and the minutes until it leaves, live when real-time |
/// | transferring to a ride, or waiting, its departure [GoController.left] | as above, "Next" before the badge, counting down to the next of its line ("–" with none, or none known) |
/// | riding | the ride's badge and the stops left, "Next stop", or the minutes to the stop |
/// | "Still on the 44?" pending | the ride's badge and "Answer", filled, with no ring |
/// | idle or arrived | nothing |
class GoBubbleView extends StatefulWidget {
  const GoBubbleView({
    super.key,
    required this.controller,
    required this.now,
    this.units = UnitSystem.metric,
  });

  final GoController controller;
  final DateTime now;
  final UnitSystem units;

  /// The most the bubble grows with the text, as go mode's large number: it's a
  /// glance, and has to leave the page under it room.
  static const maxTextScale = 2.0;

  /// The ring's width, whatever the text scale.
  static const ringWidth = 3.0;

  /// Whether go mode has a bubble to show: following a trip, and not arrived.
  static bool showsFor(GoController controller) =>
      controller.chain != null &&
      controller.state != GoState.idle &&
      controller.state != GoState.arrived;

  /// The question go mode is waiting on the rider for, if any.
  static GoNotice? _question(GoController controller) =>
      controller.notices.whereType<RodePastPrompt>().firstOrNull;

  @override
  State<GoBubbleView> createState() => _GoBubbleViewState();
}

class _GoBubbleViewState extends State<GoBubbleView> {
  /// The face last shown, kept as go mode ends or arrives, while the bubble fades.
  Widget? _last;

  GoController get controller => widget.controller;

  @override
  Widget build(BuildContext context) {
    final scaler = MediaQuery.textScalerOf(context)
        .clamp(maxScaleFactor: GoBubbleView.maxTextScale);
    return MediaQuery(
      data: MediaQuery.of(context).copyWith(textScaler: scaler),
      child: Builder(
        builder: (context) {
          final face = _face(context);
          if (face != null) _last = face;
          return _last ?? const SizedBox.shrink();
        },
      ),
    );
  }

  Widget? _face(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final cupertino = isCupertinoOf(context);
    final dark = theme.brightness == Brightness.dark;
    final f = MediaQuery.textScalerOf(context).scale(17) / 17;
    final chain = controller.chain;
    if (chain == null || !GoBubbleView.showsFor(controller)) return null;
    final rider = riderColor(theme.brightness);
    final fill = cupertino
        ? (dark
              ? CupertinoColors.systemGrey5.darkColor
              : const Color(0xfff2f2f7))
        : scheme.surfaceContainerHighest;
    final trackColor = cupertino
        ? (dark
              ? CupertinoColors.separator.darkColor
              : CupertinoColors.separator.color)
        : scheme.outlineVariant;

    final question = GoBubbleView._question(controller);
    if (question != null) {
      final route = chain.rides.elementAtOrNull(question.ride)?.route;
      return _Face(
        f: f,
        fill: scheme.primary,
        trackColor: trackColor,
        ring: null,
        two: false,
        content: DefaultTextStyle.merge(
          style: TextStyle(color: scheme.onPrimary),
          child: _line(f, false, [
            RouteBadge(route: route),
            _AnswerDot(color: scheme.onPrimary, f: f),
            _value((number: 'Answer', unit: null), null, false),
          ]),
        ),
        contentKey: 'answer ${route?.name}',
      );
    }

    final view = GoView.of(
      context,
      controller,
      now: widget.now,
      units: widget.units,
    );
    final track = view.track;
    final bubble = controller.bubble;
    final ride = controller.ride;
    final choice = ride == null ? null : chain.rides[ride];
    final minutes = switch (bubble) {
      GoMinutes(:final minutes) || GoLeave(ride: final minutes) => minutes,
      _ => null,
    };
    // Once the departure has left, the count is to the next of its line: "Next".
    final next = controller.left == null
        ? const <Widget>[]
        : [_nextWord(f, scheme.onSurfaceVariant)];
    switch (controller.state) {
      case GoState.idle || GoState.transferring:
        final mode = view.street?.mode ?? 'walking';
        if (choice == null) {
          // The last walk, to the destination.
          final value = _minutes(minutes);
          return _Face(
            f: f,
            fill: fill,
            trackColor: trackColor,
            ring: (progress: track?.progress ?? 0, color: rider),
            two: false,
            contentKey: 'last $mode $value',
            content: _line(f, false, [
              _Glyph(icon: streetIcon(mode), color: rider, size: 26 * f),
              _value(value, null, false),
              Icon(Icons.flag, size: 16 * f, color: scheme.onSurfaceVariant),
            ]),
          );
        }
        final walk = _walkMinutes(view.street?.seconds ?? 0);
        final leaves = _minutes(minutes);
        return _Face(
          f: f,
          fill: fill,
          trackColor: trackColor,
          ring: (progress: track?.progress ?? 0, color: rider),
          two: true,
          contentKey:
              'transfer $mode $walk ${next.length} ${choice.route?.name} '
              '$leaves ${view.numberColor}',
          content: Column(
            mainAxisSize: MainAxisSize.min,
            spacing: 4 * f,
            children: [
              _line(f, true, [
                Padding(
                  padding: EdgeInsets.symmetric(horizontal: f),
                  child: _Glyph(
                    icon: streetIcon(mode),
                    color: rider,
                    size: 22 * f,
                  ),
                ),
                _value(walk, null, true),
              ]),
              _line(f, true, [
                ...next,
                RouteBadge(route: choice.route),
                _value(leaves, view.numberColor, true),
              ]),
            ],
          ),
        );
      case GoState.waitingToLeave:
        final mode = view.street?.mode ?? 'walking';
        final leave = _minutes(bubble is GoLeave ? bubble.minutes : null);
        final leaves = _minutes(minutes);
        return _Face(
          f: f,
          fill: fill,
          trackColor: trackColor,
          ring: (progress: track?.progress ?? 0, color: rider),
          two: true,
          contentKey:
              'leave $mode $leave ${choice?.route?.name} $leaves '
              '${view.numberColor}',
          content: Column(
            mainAxisSize: MainAxisSize.min,
            spacing: 4 * f,
            children: [
              _line(f, true, [
                // Quieter than the number, as a unit is.
                Text(
                  'Leave',
                  maxLines: 1,
                  style: TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                    color: rider,
                  ),
                ),
                _value(leave, null, true),
              ]),
              _line(f, true, [
                RouteBadge(route: choice?.route),
                _value(leaves, view.numberColor, true),
              ]),
            ],
          ),
        );
      case GoState.waiting:
        final value = _minutes(minutes);
        return _Face(
          f: f,
          fill: fill,
          trackColor: trackColor,
          ring: (
            progress: track?.progress ?? 0,
            color: view.numberColor ?? scheme.onSurfaceVariant,
          ),
          two: false,
          contentKey:
              'wait ${next.length} ${choice?.route?.name} $value '
              '${view.numberColor}',
          content: _line(f, false, [
            ...next,
            RouteBadge(route: choice?.route),
            _value(value, view.numberColor, false),
          ]),
        );
      case GoState.riding:
        final value = switch (bubble) {
          GoStops(stops: 1) => (number: 'Next stop', unit: null),
          GoStops(:final stops) => (number: '$stops', unit: 'stops'),
          GoMinutes(minutes: final m) ||
          GoLeave(minutes: final m) => _minutes(m),
          null => (number: '–', unit: null),
        };
        return _Face(
          f: f,
          fill: fill,
          trackColor: trackColor,
          ring: (
            progress: track?.progress ?? 0,
            color: switch (track) {
              RideTrack(:final color) => color,
              _ => scheme.primary,
            },
          ),
          two: false,
          contentKey: 'ride ${choice?.route?.name} $value',
          content: _line(f, false, [
            RouteBadge(route: choice?.route),
            _value(value, null, false),
          ]),
        );
      case GoState.arrived:
        return null;
    }
  }

  /// "Next", before the badge once the departure has left.
  static Widget _nextWord(double f, Color color) => Text(
    'Next',
    maxLines: 1,
    style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600, color: color),
  );

  /// A line of the bubble: [children] in a row, [f] of their unscaled spacing apart.
  static Widget _line(double f, bool two, List<Widget> children) => Row(
    mainAxisSize: MainAxisSize.min,
    spacing: (two ? 6 : 7) * f,
    children: children,
  );

  static TextStyle _valueStyle(bool two) => TextStyle(
    fontSize: two ? 16 : 17,
    fontWeight: FontWeight.w700,
    fontFeatures: const [FontFeature.tabularFigures()],
  );

  /// A number and its unit, smaller, as the bubble writes them: "9 min". Too wide for
  /// the window, at the largest text, it ends in an ellipsis.
  static Widget _value(
    ({String number, String? unit}) value,
    Color? color,
    bool two,
  ) => Flexible(
    child: Text.rich(
      TextSpan(
        children: [
          TextSpan(text: value.number),
          if (value.unit case final unit?)
            TextSpan(
              text: ' $unit',
              style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w600),
            ),
        ],
      ),
      style: _valueStyle(two).copyWith(color: color),
      maxLines: 1,
      softWrap: false,
      overflow: TextOverflow.ellipsis,
    ),
  );

  /// Minutes counted down, as go mode's large number has them: "Now" once they're up.
  static ({String number, String? unit}) _minutes(int? m) => m == null
      ? (number: '–', unit: null)
      : m <= 0
      ? (number: 'Now', unit: null)
      : (number: '$m', unit: 'min');

  /// The minutes of a walk left, as go mode's screen writes its length.
  static ({String number, String? unit}) _walkMinutes(int seconds) {
    final m = (seconds / 60).round();
    return (number: m < 1 ? '<1' : '$m', unit: 'min');
  }
}

/// The bubble's shape, its ring and fill, around [content]: a pill of one line, or the
/// rounder box of [two]. Changing size, it eases to the new one.
class _Face extends StatelessWidget {
  const _Face({
    required this.f,
    required this.fill,
    required this.trackColor,
    required this.ring,
    required this.two,
    required this.content,
    required this.contentKey,
  });

  final double f;
  final Color fill;
  final Color trackColor;
  final ({double progress, Color color})? ring;
  final bool two;
  final Widget content;

  /// What [content] says, so a change of it fades.
  final String contentKey;

  @override
  Widget build(BuildContext context) {
    final padding = two
        ? EdgeInsets.symmetric(horizontal: 12 * f, vertical: 7 * f)
        : EdgeInsets.fromLTRB(10 * f, 0, 14 * f, 0);
    return GoBubbleRing(
      progress: ring?.progress,
      color: ring?.color ?? trackColor,
      trackColor: trackColor,
      fill: fill,
      radius: two ? 25 * f : null,
      child: Padding(
        padding: const EdgeInsets.all(GoBubbleView.ringWidth),
        child: AnimatedSize(
          duration: const Duration(milliseconds: 250),
          curve: Curves.easeOutCubic,
          child: ConstrainedBox(
            constraints: BoxConstraints(minHeight: two ? 0 : 46 * f),
            child: Padding(
              padding: padding,
              child: AnimatedSwitcher(
                duration: const Duration(milliseconds: 200),
                // The new face sets the size; the old fades out over it.
                layoutBuilder: (current, previous) => Stack(
                  alignment: Alignment.center,
                  clipBehavior: Clip.none,
                  children: [
                    for (final p in previous)
                      Positioned.fill(
                        child: OverflowBox(
                          maxWidth: double.infinity,
                          maxHeight: double.infinity,
                          child: p,
                        ),
                      ),
                    ?current,
                  ],
                ),
                child: KeyedSubtree(
                  key: ValueKey(contentKey),
                  child: Align(widthFactor: 1, heightFactor: 1, child: content),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The bubble's ring and fill: a rounded box, [radius] round or a pill with none, its
/// edge [GoBubbleView.ringWidth] wide in [trackColor] filled clockwise from the top to
/// [progress] in [color]; no ring with no [progress]. Each change eases.
class GoBubbleRing extends ImplicitlyAnimatedWidget {
  const GoBubbleRing({
    super.key,
    required this.progress,
    required this.color,
    required this.trackColor,
    required this.fill,
    required this.radius,
    required this.child,
  }) : super(duration: const Duration(milliseconds: 300));

  final double? progress;
  final Color color;
  final Color trackColor;
  final Color fill;
  final double? radius;
  final Widget child;

  @override
  AnimatedWidgetBaseState<GoBubbleRing> createState() => _RingState();
}

class _RingState extends AnimatedWidgetBaseState<GoBubbleRing> {
  Tween<double>? _progress;
  Tween<double>? _shown;
  ColorTween? _color;
  ColorTween? _track;
  ColorTween? _fill;
  Tween<double>? _round;
  Tween<double>? _radius;

  @override
  void forEachTween(TweenVisitor<dynamic> visitor) {
    _progress = visitor(
      _progress,
      widget.progress ?? _progress?.end ?? 0.0,
      (v) => Tween<double>(begin: v as double),
    ) as Tween<double>?;
    _shown = visitor(
      _shown,
      widget.progress == null ? 0.0 : 1.0,
      (v) => Tween<double>(begin: v as double),
    ) as Tween<double>?;
    _color = visitor(
      _color,
      widget.color,
      (v) => ColorTween(begin: v as Color),
    ) as ColorTween?;
    _track = visitor(
      _track,
      widget.trackColor,
      (v) => ColorTween(begin: v as Color),
    ) as ColorTween?;
    _fill = visitor(
      _fill,
      widget.fill,
      (v) => ColorTween(begin: v as Color),
    ) as ColorTween?;
    _round = visitor(
      _round,
      widget.radius == null ? 1.0 : 0.0,
      (v) => Tween<double>(begin: v as double),
    ) as Tween<double>?;
    _radius = visitor(
      _radius,
      widget.radius ?? _radius?.end ?? 0.0,
      (v) => Tween<double>(begin: v as double),
    ) as Tween<double>?;
  }

  @override
  Widget build(BuildContext context) => CustomPaint(
    painter: _RingPainter(
      progress: _progress!.evaluate(animation),
      shown: _shown!.evaluate(animation),
      color: _color!.evaluate(animation)!,
      track: _track!.evaluate(animation)!,
      fill: _fill!.evaluate(animation)!,
      round: _round!.evaluate(animation),
      radius: _radius!.evaluate(animation),
    ),
    child: widget.child,
  );
}

class _RingPainter extends CustomPainter {
  _RingPainter({
    required this.progress,
    required this.shown,
    required this.color,
    required this.track,
    required this.fill,
    required this.round,
    required this.radius,
  });

  final double progress;
  final double shown;
  final Color color;
  final Color track;
  final Color fill;
  final double round;
  final double radius;

  static const _shadows = [
    BoxShadow(color: Color(0x33000000), offset: Offset(0, 6), blurRadius: 18),
    BoxShadow(color: Color(0x24000000), offset: Offset(0, 1), blurRadius: 3),
  ];

  @override
  void paint(Canvas canvas, Size size) {
    final r = radius + (size.shortestSide / 2 - radius) * round.clamp(0.0, 1.0);
    final outer = RRect.fromRectAndRadius(
      Offset.zero & size,
      Radius.circular(math.min(r, size.shortestSide / 2)),
    );
    for (final s in _shadows) {
      canvas.drawRRect(
        outer.shift(s.offset),
        Paint()
          ..color = s.color
          ..maskFilter = MaskFilter.blur(BlurStyle.normal, s.blurSigma),
      );
    }
    // The fill under the ring, where there's none.
    canvas.drawRRect(outer, Paint()..color = fill);
    if (shown > 0) {
      final p = progress.clamp(0.0, 1.0);
      final ring = Paint()
        ..shader = SweepGradient(
          colors: [
            color.withValues(alpha: color.a * shown),
            color.withValues(alpha: color.a * shown),
            track.withValues(alpha: track.a * shown),
            track.withValues(alpha: track.a * shown),
          ],
          stops: [0, p, p, 1],
          transform: const GradientRotation(-math.pi / 2),
        ).createShader(Offset.zero & size);
      canvas.drawRRect(outer, ring);
    }
    final inner = outer.deflate(GoBubbleView.ringWidth);
    canvas.drawRRect(inner, Paint()..color = fill);
  }

  @override
  bool shouldRepaint(_RingPainter old) =>
      old.progress != progress ||
      old.shown != shown ||
      old.color != color ||
      old.track != track ||
      old.fill != fill ||
      old.round != round ||
      old.radius != radius;
}

/// A street glyph: [icon] in white on a circle of the rider's color.
class _Glyph extends StatelessWidget {
  const _Glyph({required this.icon, required this.color, required this.size});

  final IconData icon;
  final Color color;
  final double size;

  @override
  Widget build(BuildContext context) => Container(
    width: size,
    height: size,
    decoration: BoxDecoration(color: color, shape: BoxShape.circle),
    alignment: Alignment.center,
    child: Icon(icon, size: size * 0.66, color: Colors.white),
  );
}

/// The dot before "Answer": go mode is waiting on the rider.
class _AnswerDot extends StatelessWidget {
  const _AnswerDot({required this.color, required this.f});

  final Color color;
  final double f;

  @override
  Widget build(BuildContext context) => Padding(
    padding: EdgeInsets.symmetric(horizontal: 3 * f),
    child: Container(
      width: 8 * f,
      height: 8 * f,
      decoration: BoxDecoration(
        color: color,
        shape: BoxShape.circle,
        boxShadow: [
          BoxShadow(color: color.withValues(alpha: 0.3), spreadRadius: 4 * f),
        ],
      ),
    ),
  );
}

/// The app's layer for go mode's bubble, over [child], the sheet scaffold and its
/// pages: the bubble, its tooltip the first time, and its peek.
///
/// | Bubble | When | Then |
/// |---|---|---|
/// | hidden | go mode follows a trip, not arrived, and its screen isn't the page showing | shown, fading in where it was last left; the first time ever, with its tooltip |
/// | shown | go mode idle or arrived, or its screen showing | fading out |
/// | shown | tapped | go mode's screen: back to it from turn-by-turn over it, otherwise opened over the page |
/// | shown | held | the peek: go mode's top ([GoHero]) above the bubble (below when there's no room), go mode held ([GoController.hold]), until the finger lifts |
/// | shown | dragged | under the finger, and let go, carried on by its speed and eased to rest: against the side within [band] of it, inset [inset]; elsewhere where it comes to rest. Remembered ([goBubblePlace]) |
/// | tooltip shown | any touch, or [tipFor] | gone |
class GoBubbleLayer extends StatefulWidget {
  const GoBubbleLayer({super.key, required this.child});

  final Widget child;

  /// How far in from the side the bubble rests against it, and from the window's
  /// other edges.
  static const inset = 12.0;

  /// How near a side, the bubble's edge from the window's, the bubble let go rests
  /// against it.
  static const band = 76.0;

  /// How long the tooltip stays untouched.
  static const tipFor = Duration(seconds: 8);

  @override
  State<GoBubbleLayer> createState() => _GoBubbleLayerState();
}

class _GoBubbleLayerState extends State<GoBubbleLayer>
    with TickerProviderStateMixin {
  /// How long a fling carries on, as iOS's fast deceleration projects it: the speed
  /// times this.
  static const _carry = 0.099;

  static final _spring = SpringDescription.withDampingRatio(
    mass: 1,
    stiffness: 400,
    ratio: 1,
  );

  /// How often the bubble's minutes are worked out again.
  static const _tick = Duration(seconds: 15);

  GoController? _go;
  GoRouter? _router;
  SettingsStore? _settings;
  StreamSubscription<GoBubblePlace>? _watchPlace;
  StreamSubscription<UnitSystem>? _watchUnits;
  UnitSystem _units = UnitSystem.locale;

  /// Where the bubble rests, once read.
  GoBubblePlace? _place;

  /// Whether the tooltip has been shown, once read.
  bool? _tipShown;

  bool _tip = false;
  Timer? _tipTimer;
  Timer? _clock;

  late final _shown = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 200),
  )..addStatusListener(_shownStatus);
  late final _peek = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 180),
    reverseDuration: const Duration(milliseconds: 140),
  );
  late final _x = AnimationController.unbounded(vsync: this)
    ..addListener(_settling);
  late final _y = AnimationController.unbounded(vsync: this)
    ..addListener(_settling);

  /// The bubble's middle while it's dragged, or eases to rest.
  Offset? _moving;

  /// Where the bubble was laid out last.
  final _laid = _Laid();

  bool _peeking = false;
  VoidCallback? _release;

  @override
  void initState() {
    super.initState();
    GestureBinding.instance.pointerRouter.addGlobalRoute(_pointer);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final go = GoScope.of(context).controller;
    if (go != _go) {
      _go?.removeListener(_changed);
      _go = go..addListener(_changed);
    }
    final router = GoRouter.of(context);
    if (router != _router) {
      _router?.routerDelegate.removeListener(_changed);
      _router = router..routerDelegate.addListener(_changed);
    }
    final settings = StoreScope.of(context).settings;
    if (settings != _settings) {
      _settings = settings;
      unawaited(_watchPlace?.cancel());
      unawaited(_watchUnits?.cancel());
      _watchPlace = settings.watch(goBubblePlace).listen((place) {
        if (!mounted || _moving != null) return;
        _place = place;
        _changed();
      });
      _watchUnits = settings.watch(unitSystem).listen((units) {
        if (mounted && units != _units) setState(() => _units = units);
      });
      unawaited(
        settings.get(goBubbleTipShown).then((shown) {
          if (!mounted) return;
          _tipShown = shown;
          _changed();
        }),
      );
    }
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _changed();
    });
  }

  @override
  void dispose() {
    GestureBinding.instance.pointerRouter.removeGlobalRoute(_pointer);
    _go?.removeListener(_changed);
    _router?.routerDelegate.removeListener(_changed);
    unawaited(_watchPlace?.cancel());
    unawaited(_watchUnits?.cancel());
    _tipTimer?.cancel();
    _clock?.cancel();
    _release?.call();
    _shown.dispose();
    _peek.dispose();
    _x.dispose();
    _y.dispose();
    super.dispose();
  }

  /// The path of the page showing.
  String? get _path {
    try {
      return _router?.state.uri.path;
    } on Object {
      // Before the router has a page.
      return null;
    }
  }

  /// Whether the bubble is wanted now.
  bool get _wanted {
    final go = _go;
    final path = _path;
    return go != null &&
        GoBubbleView.showsFor(go) &&
        path != null &&
        path != goLocation &&
        _place != null &&
        _tipShown != null;
  }

  void _changed() {
    if (!mounted) return;
    final wanted = _wanted;
    if (wanted &&
        _shown.status != AnimationStatus.forward &&
        !_shown.isCompleted) {
      unawaited(_shown.forward());
      _clock ??= Timer.periodic(_tick, (_) {
        if (mounted) setState(() {});
      });
    } else if (!wanted && (_shown.isForwardOrCompleted)) {
      unawaited(_shown.reverse());
      _clock?.cancel();
      _clock = null;
      _dismissTip();
      _endPeek();
    }
    setState(() {});
  }

  /// Once the bubble is in, the first time ever, its tooltip.
  void _shownStatus(AnimationStatus status) {
    if (!mounted) return;
    if (status == AnimationStatus.completed && _tipShown == false && _wanted) {
      _tipShown = true;
      _tip = true;
      unawaited(_settings!.set(goBubbleTipShown, true));
      _tipTimer = Timer(GoBubbleLayer.tipFor, _dismissTip);
    }
    setState(() {});
  }

  void _pointer(PointerEvent event) {
    if (event is PointerDownEvent && _tip) _dismissTip();
  }

  void _dismissTip() {
    _tipTimer?.cancel();
    _tipTimer = null;
    if (_tip && mounted) setState(() => _tip = false);
  }

  /// Back to go mode's screen if it's under the page showing, turn-by-turn going on
  /// if that's what's over it; otherwise over the page.
  void _open() {
    final router = _router;
    if (router != null) showGoScreen(router);
  }

  void _startPeek() {
    Haptics.impact();
    _release ??= _go?.hold();
    setState(() => _peeking = true);
    unawaited(_peek.forward());
  }

  void _endPeek() {
    final release = _release;
    _release = null;
    release?.call();
    if (!_peeking) return;
    unawaited(
      _peek.reverse().then((_) {
        if (mounted) setState(() => _peeking = false);
      }),
    );
  }

  /// The room the bubble rests in: the window, clear of the system's bars, the
  /// keyboard and the app's navigation bar, inset.
  Rect _bounds(Size size) {
    final media = MediaQuery.of(context);
    final padding = media.viewPadding;
    final bottom = math.max(
      padding.bottom + AppNavigationBar.heightOf(context),
      media.viewInsets.bottom,
    );
    return Rect.fromLTRB(
      padding.left + GoBubbleLayer.inset,
      padding.top + GoBubbleLayer.inset,
      size.width - padding.right - GoBubbleLayer.inset,
      size.height - bottom - GoBubbleLayer.inset,
    );
  }

  /// [center] moved so a bubble of [size] there is inside [bounds].
  static Offset _clamp(Offset center, Size size, Rect bounds) => Offset(
    _within(
      center.dx,
      bounds.left + size.width / 2,
      bounds.right - size.width / 2,
    ),
    _within(
      center.dy,
      bounds.top + size.height / 2,
      bounds.bottom - size.height / 2,
    ),
  );

  static double _within(double v, double lo, double hi) =>
      hi < lo ? (lo + hi) / 2 : v.clamp(lo, hi);

  void _dragStart(DragStartDetails details) {
    _dismissTip();
    _x.stop();
    _y.stop();
    final rect = _laid.bubble;
    if (rect == null) return;
    setState(() => _moving = _moving ?? rect.center);
  }

  void _dragUpdate(DragUpdateDetails details) {
    final moving = _moving;
    final rect = _laid.bubble;
    final window = _laid.window;
    if (moving == null || rect == null || window == null) return;
    setState(
      () =>
          _moving = _clamp(moving + details.delta, rect.size, _bounds(window)),
    );
  }

  void _dragEnd(DragEndDetails details) {
    final moving = _moving;
    final rect = _laid.bubble;
    final window = _laid.window;
    if (moving == null || rect == null || window == null) return;
    final velocity = details.velocity.pixelsPerSecond;
    final bounds = _bounds(window);
    final size = rect.size;
    final padding = MediaQuery.viewPaddingOf(context);
    final projected = _clamp(moving + velocity * _carry, size, bounds);
    final left = projected.dx - size.width / 2 - padding.left;
    final right = window.width - padding.right - projected.dx - size.width / 2;
    final GoBubbleSide side;
    if (left < GoBubbleLayer.band && left <= right) {
      side = GoBubbleSide.left;
    } else if (right < GoBubbleLayer.band) {
      side = GoBubbleSide.right;
    } else {
      side = GoBubbleSide.free;
    }
    final target = Offset(switch (side) {
      GoBubbleSide.left => bounds.left + size.width / 2,
      GoBubbleSide.right => bounds.right - size.width / 2,
      GoBubbleSide.free => projected.dx,
    }, projected.dy);
    final place = GoBubblePlace(
      side,
      x: ((target.dx - bounds.left) / bounds.width).clamp(0.0, 1.0),
      y: ((target.dy - bounds.top) / bounds.height).clamp(0.0, 1.0),
    );
    if ((target - moving).distance < 0.5) {
      _rest(place);
      return;
    }
    _x.value = moving.dx;
    _y.value = moving.dy;
    unawaited(
      Future.wait([
        _x.animateWith(
          SpringSimulation(_spring, moving.dx, target.dx, velocity.dx),
        ),
        _y.animateWith(
          SpringSimulation(_spring, moving.dy, target.dy, velocity.dy),
        ),
      ]).then((_) {
        if (mounted && !_x.isAnimating && !_y.isAnimating) _rest(place);
      }),
    );
  }

  void _settling() {
    if (_x.isAnimating || _y.isAnimating) {
      setState(() => _moving = Offset(_x.value, _y.value));
    }
  }

  void _rest(GoBubblePlace place) {
    setState(() {
      _place = place;
      _moving = null;
    });
    unawaited(_settings?.set(goBubblePlace, place));
  }

  @override
  Widget build(BuildContext context) {
    final go = _go!;
    final place = _place;
    final visible = place != null && !_shown.isDismissed;
    final media = MediaQuery.of(context);
    // The side the bubble's on, for which way its tooltip and peek line up.
    final onRight = switch (place?.side) {
      GoBubbleSide.right => true,
      GoBubbleSide.left => false,
      _ => (place?.x ?? 1) >= 0.5,
    };
    final upper = (place?.y ?? 0.42) < 0.25;
    final now = DirectionsScope.of(context).clock();
    return Stack(
      fit: StackFit.expand,
      children: [
        widget.child,
        if (visible) ...[
          if (_peeking)
            IgnorePointer(
              child: FadeTransition(
                opacity: _peek,
                child: const ColoredBox(color: Color(0x24000000)),
              ),
            ),
          // Text styles, without taking touches.
          Material(
            type: MaterialType.transparency,
            child: CustomMultiChildLayout(
              delegate: _BubbleLayout(
                bounds: _bounds(media.size),
                place: place,
                moving: _moving,
                tipBelow: upper,
                onRight: onRight,
                laid: _laid,
              ),
              children: [
                if (_peeking)
                  LayoutId(
                    id: _Part.peek,
                    child: IgnorePointer(
                      child: ScaleTransition(
                        alignment: Alignment(
                          onRight ? 0.8 : -0.8,
                          upper ? -1 : 1,
                        ),
                        scale: Tween(begin: 0.92, end: 1.0).animate(
                          CurvedAnimation(parent: _peek, curve: Curves.easeOut),
                        ),
                        child: FadeTransition(
                          opacity: _peek,
                          child: _Peek(
                            controller: go,
                            now: now,
                            units: _units.onDevice,
                          ),
                        ),
                      ),
                    ),
                  ),
                if (_tip)
                  LayoutId(
                    id: _Part.tip,
                    child: _Tip(below: upper, onRight: onRight),
                  ),
                LayoutId(
                  id: _Part.bubble,
                  child: FadeTransition(
                    opacity: _shown,
                    child: ScaleTransition(
                      scale: Tween(begin: 0.85, end: 1.0).animate(
                        CurvedAnimation(parent: _shown, curve: Curves.easeOut),
                      ),
                      child: ScaleTransition(
                        scale: Tween(begin: 1.0, end: 1.06).animate(_peek),
                        child: Semantics(
                          button: true,
                          label: 'Go mode',
                          hint: 'Tap to return. Hold to peek.',
                          child: GestureDetector(
                            key: goBubbleKey,
                            behavior: HitTestBehavior.opaque,
                            onTap: _shown.isForwardOrCompleted ? _open : null,
                            onLongPressStart: (_) => _startPeek(),
                            onLongPressEnd: (_) => _endPeek(),
                            onLongPressCancel: _endPeek,
                            // From where the finger went down, so the bubble
                            // stays under it.
                            dragStartBehavior: DragStartBehavior.down,
                            onPanStart: _dragStart,
                            onPanUpdate: _dragUpdate,
                            onPanEnd: _dragEnd,
                            child: GoBubbleView(
                              controller: go,
                              now: now,
                              units: _units.onDevice,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ],
      ],
    );
  }
}

/// The key of the bubble's gesture detector, for tests to tap, hold and drag.
const goBubbleKey = Key('go bubble');

enum _Part { bubble, tip, peek }

/// Where the bubble was last laid out, and the window it was laid out in.
class _Laid {
  Rect? bubble;
  Size? window;
}

/// Lays out the bubble at [moving], its middle, or else at [place], kept inside
/// [bounds], with its anchor where it is as it changes size: its side against a side,
/// otherwise its middle. Then the tooltip over it ([tipBelow], under it), and the peek
/// over it, or under it where there's no room over it.
class _BubbleLayout extends MultiChildLayoutDelegate {
  _BubbleLayout({
    required this.bounds,
    required this.place,
    required this.moving,
    required this.tipBelow,
    required this.onRight,
    required this.laid,
  });

  final Rect bounds;
  final GoBubblePlace place;
  final Offset? moving;
  final bool tipBelow;
  final bool onRight;
  final _Laid laid;

  static const _gap = 12.0;

  @override
  void performLayout(Size size) {
    final bubble = layoutChild(
      _Part.bubble,
      BoxConstraints.loose(Size(bounds.width, bounds.height)),
    );
    final Offset center;
    if (moving case final m?) {
      center = m;
    } else {
      final y = bounds.top + place.y * bounds.height;
      center = switch (place.side) {
        GoBubbleSide.left => Offset(bounds.left + bubble.width / 2, y),
        GoBubbleSide.right => Offset(bounds.right - bubble.width / 2, y),
        GoBubbleSide.free => Offset(bounds.left + place.x * bounds.width, y),
      };
    }
    final c = _GoBubbleLayerState._clamp(center, bubble, bounds);
    final rect = Rect.fromCenter(
      center: c,
      width: bubble.width,
      height: bubble.height,
    );
    positionChild(_Part.bubble, rect.topLeft);
    laid
      ..bubble = rect
      ..window = size;
    double alongside(double width) => _GoBubbleLayerState._within(
      onRight ? rect.right - width : rect.left,
      0,
      size.width - width,
    );
    if (hasChild(_Part.tip)) {
      final tip = layoutChild(
        _Part.tip,
        BoxConstraints.loose(Size(bounds.width, bounds.height)),
      );
      positionChild(
        _Part.tip,
        Offset(
          alongside(tip.width),
          tipBelow ? rect.bottom + 4 : rect.top - 4 - tip.height,
        ),
      );
    }
    if (hasChild(_Part.peek)) {
      final width = math.min(bounds.width, 420.0);
      final peek = layoutChild(
        _Part.peek,
        BoxConstraints(
          maxWidth: width,
          minWidth: width,
          maxHeight: size.height,
        ),
      );
      final above = rect.top - _gap - peek.height;
      final below = rect.bottom + _gap;
      final double top;
      if (above >= bounds.top) {
        top = above;
      } else if (below + peek.height <= bounds.bottom) {
        top = below;
      } else {
        top = _GoBubbleLayerState._within(
          rect.top - bounds.top >= bounds.bottom - rect.bottom ? above : below,
          bounds.top,
          bounds.bottom - peek.height,
        );
      }
      positionChild(
        _Part.peek,
        Offset(
          _GoBubbleLayerState._within(
            onRight ? rect.right - width : rect.left,
            bounds.left,
            bounds.right - width,
          ),
          top,
        ),
      );
    }
  }

  @override
  bool shouldRelayout(_BubbleLayout old) =>
      old.bounds != bounds ||
      old.place != place ||
      old.moving != moving ||
      old.tipBelow != tipBelow ||
      old.onRight != onRight;
}

/// The peek: go mode's top as its screen has it, on a card, with nothing to tap.
class _Peek extends StatelessWidget {
  const _Peek({
    required this.controller,
    required this.now,
    required this.units,
  });

  final GoController controller;
  final DateTime now;
  final UnitSystem units;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    return Material(
      key: goPeekKey,
      color: cupertino
          ? theme.colorScheme.surfaceContainerLow
          : theme.colorScheme.surfaceContainerHigh,
      elevation: 12,
      shadowColor: Colors.black,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(cupertino ? 30 : 24),
      ),
      clipBehavior: Clip.antiAlias,
      child: Padding(
        padding: EdgeInsets.only(top: 6, bottom: cupertino ? 8 : 0),
        child: GoHero(
          controller: controller,
          now: now,
          units: units,
          onEnd: () {},
          onChangeLine: (_) {},
        ),
      ),
    );
  }
}

/// The key of the peek's card, for tests.
const goPeekKey = Key('go peek');

/// The tooltip the first time the bubble shows: "Tap to return. Hold to peek.",
/// pointing at the bubble [below] it or, with [below], over it, on its side.
class _Tip extends StatelessWidget {
  const _Tip({required this.below, required this.onRight});

  final bool below;
  final bool onRight;

  static const text = 'Tap to return. Hold to peek.';

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final cupertino = isCupertinoOf(context);
    final color = scheme.inverseSurface;
    final radius = cupertino ? 14.0 : 8.0;
    final arrow = Align(
      alignment: onRight ? Alignment.centerRight : Alignment.centerLeft,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 20),
        child: CustomPaint(
          size: const Size(14, 7),
          painter: _ArrowPainter(color: color, up: below),
        ),
      ),
    );
    return IgnorePointer(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: onRight
            ? CrossAxisAlignment.end
            : CrossAxisAlignment.start,
        children: [
          if (below) arrow,
          Material(
            color: color,
            elevation: 4,
            borderRadius: BorderRadius.circular(radius),
            child: Padding(
              padding: cupertino
                  ? const EdgeInsets.symmetric(horizontal: 14, vertical: 10)
                  : const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Text(
                text,
                style: TextStyle(
                  color: scheme.onInverseSurface,
                  fontSize: cupertino ? 14 : 13,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ),
          ),
          if (!below) arrow,
        ],
      ),
    );
  }
}

class _ArrowPainter extends CustomPainter {
  _ArrowPainter({required this.color, required this.up});

  final Color color;
  final bool up;

  @override
  void paint(Canvas canvas, Size size) {
    final path = up
        ? (Path()
            ..moveTo(0, size.height)
            ..lineTo(size.width / 2, 0)
            ..lineTo(size.width, size.height))
        : (Path()
            ..moveTo(0, 0)
            ..lineTo(size.width / 2, size.height)
            ..lineTo(size.width, 0));
    canvas.drawPath(path..close(), Paint()..color = color);
  }

  @override
  bool shouldRepaint(_ArrowPainter old) => old.color != color || old.up != up;
}
