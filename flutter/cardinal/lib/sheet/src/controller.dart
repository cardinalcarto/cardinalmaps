part of '../sheet.dart';

enum _Phase {
  /// At rest, or not yet placed.
  idle,

  /// Following a finger (or a mouse wheel).
  held,

  /// Springing to an anchor.
  settling,

  /// Gliding to a stop within a range, from within it or from outside (see
  /// [SheetRange]).
  gliding,

  /// Coasting with a fling to the anchor it's caught at, for the spring to take over
  /// there.
  coasting,

  /// Following a page transition.
  transition,
}

/// Where the sheet is, and the way to move it.
///
/// Its value is the sheet's extent: how far it's pulled up, in logical pixels from the
/// bottom of the screen. Listeners hear about every change, every frame the sheet moves.
class SheetController extends ChangeNotifier
    implements ValueListenable<double> {
  SheetController({
    required TickerProvider vsync,
    this._physics = const SheetPhysics(),
  }) : _spring = AnimationController.unbounded(vsync: vsync) {
    _spring.addListener(_handleSpringTick);
  }

  final AnimationController _spring;
  Timer? _wheelSettle;

  SheetPhysics get physics => _physics;
  SheetPhysics _physics;
  set physics(SheetPhysics value) {
    if (value == _physics) return;
    _physics = value;
    // Gravity may have changed; the scaffold places the anchors again.
    notifyListeners();
  }

  _Phase _phase = _Phase.idle;

  @override
  double get value => extent;

  /// How far the sheet is pulled up, in logical pixels.
  double get extent => _extent ?? 0;
  double? _extent;

  /// Whether the sheet has been placed yet.
  bool get hasExtent => _extent != null;

  double? _mapInsetExtent;

  void _setMapInsetExtent(double? extent) {
    if (_mapInsetExtent == extent) return;
    _mapInsetExtent = extent;
    notifyListeners();
  }

  /// The current page's anchors, lowest first.
  List<ResolvedAnchor> get anchors => _anchors;
  List<ResolvedAnchor> _anchors = const [];

  /// The current page's ranges (see [SheetRange]), lowest first.
  List<ResolvedRange> get ranges => _ranges;
  List<ResolvedRange> _ranges = const [];

  /// The anchor the sheet is resting at, or null while it's moving or resting within a
  /// range.
  SheetAnchor? get restingAt => switch (_rest) {
    _AtAnchor(:final anchor) => anchor,
    _ => null,
  };

  /// The range the sheet is resting within, away from its ends, or null while it's
  /// moving or resting at an anchor.
  SheetRange? get restingIn => switch (_rest) {
    _InRange(:final range) => range,
    _ => null,
  };

  /// Whether the sheet is at rest, at an anchor or within a range.
  bool get isResting => _rest != null;

  _Rest? get _rest => _resting;
  _Rest? _resting;
  set _rest(_Rest? value) {
    _resting = value;
    _collapsed.value = value is _AtAnchor && value.anchor is _CollapsedAnchor;
  }

  /// Whether the sheet is resting out of sight at [SheetAnchor.collapsed]. It stops
  /// being collapsed as soon as it starts moving again.
  bool get isCollapsed => _collapsed.value;

  /// [isCollapsed], to listen to.
  ValueListenable<bool> get collapsed => _collapsed;
  final _collapsed = ValueNotifier<bool>(false);

  /// Whether the next page to become current rests collapsed ([arriveCollapsed]).
  bool _arriveCollapsed = false;

  /// Has the next page to become current, pushed, gone back to or put in place of
  /// this one, rest at [SheetAnchor.collapsed] if it's [SheetContent.collapsible],
  /// rather than where it would: for leaving a page that was pulled down out of sight
  /// for one that shows nothing until it's brought back, without the sheet coming up
  /// on the way. A page that isn't collapsible rests as ever, and the request is spent
  /// either way.
  void arriveCollapsed() => _arriveCollapsed = true;

  /// Whether the page arriving rests collapsed ([arriveCollapsed]): from the request
  /// until its transition ends. A page coming back while it is shouldn't bring back
  /// what it had up when it was left (its anchor, a search, the keyboard).
  bool get arrivingCollapsed => _arriveCollapsed || _collapsingArrival;

  /// Whether a page is arriving collapsed, its transition not yet over.
  bool _collapsingArrival = false;

  /// Where the current page's sheet first rests (see [SheetContent.initialAnchor] and
  /// [SheetContent.initialSection]), for [expand].
  _Rest? _initial;

  /// Brings a collapsed sheet back up to where the current page first rests. Does
  /// nothing unless it's collapsed.
  void expand() {
    if (!isCollapsed) return;
    switch (_initial) {
      case _AtAnchor(:final anchor):
        animateTo(anchor);
      case final _InRange rest:
        final extent = rest.extentIn(_anchors, _ranges);
        if (extent != null && !isTransitioning) {
          _asked = null;
          _springTo(rest, extent, 0);
        }
      case null:
        break;
    }
  }

  /// The furthest the sheet can be pulled up at all.
  double _maxExtent = double.infinity;

  /// The lowest the sheet goes, even pulled past its lowest anchor: the keyboard's top.
  double _floor = 0;

  /// The lowest the sheet rests: its lowest anchor, or the bottom of a range below it.
  double get _min {
    final range = _ranges.firstOrNull?.lower;
    if (_anchors.isEmpty) return range ?? 0;
    return range == null
        ? _anchors.first.extent
        : math.min(range, _anchors.first.extent);
  }

  /// The highest the sheet rests: its highest anchor, or the top of a range above it.
  double get _max {
    final range = _ranges.map((r) => r.upper).maxOrNull;
    if (_anchors.isEmpty) return range ?? _maxExtent;
    return range == null
        ? _anchors.last.extent
        : math.max(range, _anchors.last.extent);
  }

  /// Whether dragging moves the sheet: see [SheetContent.draggable].
  bool get isDraggable => _draggable;
  bool _draggable = true;

  /// Whether the sheet has reached its top stop, where any longer content scrolls.
  bool get isAtMax => extent >= _max - _epsilon;

  /// Whether a finger (or a mouse wheel) is moving the sheet.
  bool get isHeld => _phase == _Phase.held;

  /// Whether a page transition is moving the sheet.
  bool get isTransitioning => _phase == _Phase.transition;

  /// Springs the sheet to [anchor], one of the current page's anchors or an end of one
  /// of its ranges, keeping whatever speed it has. If a page transition has the sheet,
  /// or the current page doesn't have that anchor yet, as when it's about to add it,
  /// once that's over.
  ///
  /// The page it's asked of is the page as the frame this is called in lays it out
  /// (the next frame, between frames). So a page that changes its content, its anchors
  /// or its ranges can ask in the same breath, before or after it marks itself to build
  /// or while it builds, and the sheet goes to where the new content has [anchor], in
  /// one motion from where it is: staying where it is, if that's where it rests
  /// already. If the new content hasn't got it, that's a page that doesn't have it yet.
  void animateTo(SheetAnchor anchor) => _animateTo(_AtAnchor(anchor));

  /// Springs to a position within [range], following layout changes just as
  /// [animateTo] does. Zero is the lower end and one the upper.
  void animateWithin(SheetRange range, double fraction) {
    assert(fraction >= 0 && fraction <= 1);
    _animateTo(_InRange(range, fraction));
  }

  void _animateTo(_Rest goal) {
    _awaited = null;
    _asked = null;
    final scheduler = SchedulerBinding.instance;
    final laidOut =
        scheduler.schedulerPhase == SchedulerPhase.postFrameCallbacks;
    if (laidOut) {
      // After a frame the page is laid out, though the scaffold may not have said so
      // yet: from where the sheet is, before it follows anything that moved.
      _asked = goal;
      _takeAnchors?.call();
      _asked = null;
    }
    final target = _placeOf(goal);
    if (isTransitioning || target == null) {
      _awaited = goal;
      return;
    }
    _springTo(
      target.$1,
      target.$2,
      _phase == _Phase.settling ? _spring.velocity : 0,
    );
    if (laidOut) return;
    // Sprung from where it is, towards where the page had the goal last frame:
    // [_setAnchors] turns it to where this frame has it before the spring first moves.
    _asked = goal;
    scheduler
      ..addPostFrameCallback((_) {
        if (_asked == null) return;
        _takeAnchors?.call();
        _asked = null;
      })
      ..ensureVisualUpdate();
  }

  /// The rest to spring to as soon as the current page has it.
  _Rest? _awaited;

  /// The rest [_animateTo] sprang the sheet to, until the frame it was asked in is
  /// laid out: the page may place it elsewhere in that frame, or drop it.
  _Rest? _asked;

  /// Has the scaffold showing this sheet give it the current page's anchors as they're
  /// laid out now (see [_setAnchors]), rather than after the frame.
  VoidCallback? _takeAnchors;

  /// Where [goal] is on this page. An anchor can also name a range's end.
  (_Rest, double)? _placeOf(_Rest? goal) {
    if (goal == null) return null;
    if (goal is _InRange) {
      final extent = goal.extentIn(_anchors, _ranges);
      return extent == null ? null : (goal, extent);
    }
    final anchor = (goal as _AtAnchor).anchor;
    if (_anchors.firstWhereOrNull((a) => a.anchor == anchor) case final a?) {
      return (_AtAnchor(a.anchor), a.extent);
    }
    for (final range in _ranges) {
      if (range.range.from != anchor && range.range.to != anchor) continue;
      final end = range.extentOf(anchor);
      return (_InRange(range.range, range.fractionOf(end)), end);
    }
    return null;
  }

  /// Springs the sheet to the next stop up, an anchor or the top of a range, or back to
  /// the lowest from the highest.
  void cycle() {
    if (isTransitioning || _anchors.isEmpty || !_draggable) return;
    // Never down out of sight: that's for a drag.
    final stops = <(_Rest, double)>[
      for (final a in _anchors)
        if (a.anchor is! _CollapsedAnchor) (_AtAnchor(a.anchor), a.extent),
      for (final r in _ranges)
        if (!_anchors.any((a) => (a.extent - r.upper).abs() < _epsilon))
          (_InRange(r.range, 1), r.upper),
    ]..sort((a, b) => a.$2.compareTo(b.$2));
    final next =
        stops.firstWhereOrNull((s) => s.$2 > extent + _epsilon) ??
        stops.firstWhere((s) => s.$1 is _AtAnchor);
    _asked = null;
    _springTo(next.$1, next.$2, 0);
  }

  /// Stops the sheet where it is, for a finger to take hold of it.
  ///
  /// Only [release] with the same [holder] lets go of it, so whatever took hold last
  /// decides where it settles.
  void hold({Object? holder}) {
    if (isTransitioning || !_draggable) return;
    _awaited = null;
    _asked = null;
    _spring.stop();
    _wheelSettle?.cancel();
    _phase = _Phase.held;
    _holder = holder;
    _stretchFrom = extent;
    _carryOn = null;
    _rest = null;
  }

  Object? _holder;

  /// A drag that catches a spring above the top can lower it immediately.
  /// Only unwind the extra stretch this finger added.
  double _stretchFrom = 0;

  /// Whether [holder] is holding the sheet.
  bool isHeldBy(Object? holder) => isHeld && _holder == holder;

  /// Moves a held sheet by [delta] logical pixels (positive upwards), as far as its
  /// anchors allow, and returns how much of [delta] it took: the rest is for the content
  /// to scroll by. Below the lowest anchor the sheet follows with resistance, down to
  /// the keyboard's top while it shows. With [stretch], it also follows above
  /// its highest stop when there is no content to scroll.
  double dragBy(double delta, {bool stretch = false}) {
    if (!isHeld || _anchors.isEmpty) return 0;
    var extent = this.extent;
    var rest = delta;
    final resistance = _physics.overdragResistance;
    final top = _max;
    final lift = _physics._stretchResistance;
    final stretchedFrom = math.max(top, _stretchFrom);
    if (extent > stretchedFrom && rest < 0 && lift > 0) {
      final step = math.max(rest, (stretchedFrom - extent) / lift);
      extent += step * lift;
      rest -= step;
    }
    if (rest < 0) {
      final free = math.max(0.0, extent - _min);
      final step = math.max(rest, -free);
      extent += step;
      rest -= step;
      if (rest < 0) {
        extent = math.max(math.min(_floor, extent), extent + rest * resistance);
      }
      rest = 0;
    } else {
      if (extent < _min) {
        final step = math.min(rest, (_min - extent) / resistance);
        extent += step * resistance;
        rest -= step;
      }
      final step = math.min(rest, math.max(0.0, top - extent));
      extent += step;
      rest -= step;
      if (stretch && rest > 0) {
        extent = math.min(_maxExtent, extent + rest * lift);
        rest = 0;
      }
    }
    _stretchFrom = math.min(_stretchFrom, extent);
    _set(extent);
    return delta - rest;
  }

  /// Lets go of a sheet [holder] is holding, moving at [velocity] (logical pixels per
  /// second, positive upwards), springing it to the anchor [SheetPhysics.target] picks,
  /// or gliding to a stop in a range (see [SheetRange]) as [SheetPhysics.glide] has it:
  /// within the range it was let go in, or on into one ahead of it if no anchor on the
  /// way catches the fling. That's one motion from here to where it stops, at the
  /// fling's own speed all the way, over the anchors it passes.
  ///
  /// If the fling would carry the sheet past the top of a range that
  /// [SheetRange.carriesIntoScroll], where that's as high as the sheet goes, from
  /// within the range or on its way into it, it glides there instead and calls
  /// [carryOn] with the speed it has left, for the content to scroll on with.
  void release(
    double velocity, {
    Object? holder,
    ValueChanged<double>? carryOn,
  }) {
    if (!isHeldBy(holder)) return;
    final from = extent;
    final decision =
        (carryOn == null ? null : _carryIntoScroll(velocity, carryOn)) ??
        _settle(velocity);
    if (SheetLog.enabled) {
      debugPrint(
        SheetLog.release(
          extent: from,
          velocity: velocity,
          anchors: _anchors,
          ranges: _ranges,
          decision: decision,
          content: holder is _SheetScrollPosition,
          carries: carryOn != null,
          finger: _finger,
        ),
      );
      _finger = null;
    }
  }

  /// How fast the finger that last lifted from the sheet was moving, for [SheetLog].
  VelocityEstimate? _finger;

  /// Called with the speed left when a glide reaches the highest anchor.
  ValueChanged<double>? _carryOn;

  /// Glides the sheet up to the top of a range, as high as it goes, at [velocity], then
  /// hands what's left of its speed to [carryOn], if the range lets it and the fling
  /// would carry it that far: from within the range, or into it from below. Null if
  /// not.
  SheetDecision? _carryIntoScroll(
    double velocity,
    ValueChanged<double> carryOn,
  ) {
    if (velocity < _physics.minFlingVelocity || _anchors.isEmpty) return null;
    final top = _max;
    bool carries(ResolvedRange r) =>
        r.range.carriesIntoScroll && (r.upper - top).abs() < _epsilon;
    // The range it's in, or the one the fling glides into from below.
    var range = _ranges.firstWhereOrNull(
      (r) => carries(r) && r.contains(extent),
    );
    if (range == null) {
      final entered = _entered(velocity);
      if (entered != null && carries(entered)) range = entered;
    }
    if (range == null) return null;
    final landing = _physics.landing(extent, velocity);
    if (landing <= top + _epsilon) return null;
    final decision = SheetDecision.range(
      SheetRule.carriedIntoScroll,
      range,
      range.upper,
      landing: landing,
      at: top,
      arrival: SheetLog.enabled
          ? _physics.speedAt(extent, velocity, top)
          : null,
    );
    _wheelSettle?.cancel();
    _spring.stop();
    _settlingTo = null;
    _glideIn(range, velocity, carryOn: carryOn);
    return decision;
  }

  /// The range a release at [velocity] glides into from outside every range (see
  /// [SheetPhysics.glide]), if it does.
  ResolvedRange? _entered(double velocity) {
    final decision = _physics.decide(_anchors, _ranges, extent, velocity);
    return decision.rule == SheetRule.glideIntoRange ? decision.range : null;
  }

  /// Moves the sheet by [delta] for a mouse wheel, settling once the wheel stops.
  void _nudge(double delta) {
    if (isTransitioning || _anchors.isEmpty) return;
    hold();
    _set((extent + delta).clamp(_min, _max));
    _wheelSettle = Timer(const Duration(milliseconds: 150), () {
      if (isHeld) _settle(0);
    });
  }

  /// Sets the sheet on its way to where it rests from here, let go at [velocity], and
  /// says where that is and why: null on a page with no anchors, which rests nowhere.
  SheetDecision? _settle(double velocity) {
    if (_anchors.isEmpty) {
      _phase = _Phase.idle;
      return null;
    }
    // The highest stop can be the end of a free range with no anchor.
    // Spring back there, without falling through to the anchor below it.
    final top = _max;
    if (extent > top) {
      final decision = _physics.decide(_anchors, _ranges, top, 0);
      final rest = switch (decision.range) {
        final range? => _restIn(range, top),
        null => _AtAnchor(decision.anchor!.anchor),
      };
      _springTo(rest, top, velocity * _physics._stretchResistance);
      return decision;
    }
    final decision = _physics.decide(_anchors, _ranges, extent, velocity);
    // Pulled down past the bottom of a range, with no anchor from here up to it: back
    // up to it, as to an anchor there, unless an anchor below it (collapsed, say) is
    // nearer or catches the fling, or the fling carries on into the range.
    final bottom = _ranges.firstOrNull;
    if (decision.rule != SheetRule.glideIntoRange &&
        bottom != null &&
        extent < bottom.lower - _epsilon &&
        !_anchors.any(
          (a) =>
              a.extent > extent + _epsilon &&
              a.extent < bottom.lower + _epsilon,
        )) {
      final end = bottom.fromIsUpper ? bottom.range.to : bottom.range.from;
      final stops = [
        for (final a in _anchors)
          if (a.extent < bottom.lower - _epsilon) a,
        ResolvedAnchor(end, bottom.lower, end.gravity ?? _physics.gravity),
      ];
      final caught = _physics._catch(stops, extent, velocity);
      if (caught.anchor != stops.last) {
        _catchOn(caught.anchor!, velocity);
        return caught;
      }
      _springTo(_InRange(bottom.range, 0), bottom.lower, velocity);
      return SheetDecision.range(
        caught.rule,
        bottom,
        bottom.lower,
        landing: caught.landing,
        at: caught.at,
        arrival: caught.arrival,
        gravity: caught.gravity,
      );
    }
    if (decision.range case final range?) {
      _glideTo(range, decision.extent, velocity);
    } else {
      _catchOn(decision.anchor!, velocity);
    }
    return decision;
  }

  /// Settles on [target], let go at [velocity]. A fling that would carry the sheet past
  /// it coasts there, and the spring takes over at the anchor with the speed it has
  /// left, running on past it as far as that momentum takes it before coming back; a
  /// slower one springs from here, easing in.
  void _catchOn(ResolvedAnchor target, double velocity) {
    final toward = target.extent - extent;
    final passes =
        velocity.abs() >= _physics.minFlingVelocity &&
        toward.abs() > _epsilon &&
        velocity.sign == toward.sign &&
        (_physics.landing(extent, velocity) - target.extent) * toward.sign >
            _epsilon;
    if (passes) {
      _coastTo(_AtAnchor(target.anchor), target.extent, velocity);
    } else {
      _settleOn(target, velocity);
    }
  }

  /// Where the sheet is coasting to, and that rest's extent.
  _Rest? _coastingTo;
  double _coastingExtent = 0;

  /// Which way the sheet is coasting: 1 up, -1 down.
  double _coastingDirection = 0;

  /// Coasts the sheet from where it is at [velocity] to [to], to spring on from there to
  /// rest at [target].
  void _coastTo(_Rest target, double to, double velocity) {
    _wheelSettle?.cancel();
    _spring.stop();
    _settlingTo = null;
    _glidingIn = null;
    _carryOn = null;
    _phase = _Phase.coasting;
    _rest = null;
    _coastingTo = target;
    _coastingExtent = to;
    _coastingDirection = velocity.sign;
    _spring.value = extent;
    _spring.animateWith(_physics.coast(extent, velocity)).then((_) {
      // Run out of speed just short of it.
      if (_phase == _Phase.coasting) _arrive(0);
    });
  }

  /// Hands a coasting sheet, at [velocity], to the spring at where it was coasting to.
  void _arrive(double velocity) {
    final target = _coastingTo;
    _coastingTo = null;
    _spring.stop();
    if (target == null) {
      _settle(velocity);
      return;
    }
    _set(_coastingExtent);
    _springTo(target, _coastingExtent, velocity);
  }

  /// Glides the sheet from where it is at [velocity] to a stop at [landing] within
  /// [range], one of the current ranges, slowing as [SheetPhysics.coast] has it.
  void _glideTo(ResolvedRange range, double landing, double velocity) {
    _wheelSettle?.cancel();
    _spring.stop();
    _settlingTo = null;
    if (velocity.abs() < _physics.minFlingVelocity ||
        (landing - extent).abs() < _epsilon) {
      _restWithin(range, extent);
      return;
    }
    _glideIn(range, velocity);
  }

  /// Sets the sheet coasting from where it is at [velocity], to stop in [range]: the
  /// one coast all the way, whether it starts within the range or outside it, so it
  /// passes over the range's near end, and any anchor on the way to it, at the speed
  /// the fling has there.
  void _glideIn(
    ResolvedRange range,
    double velocity, {
    ValueChanged<double>? carryOn,
  }) {
    _phase = _Phase.gliding;
    _rest = null;
    _glidingIn = range.range;
    _glidingFrom = range.contains(extent) ? 0 : velocity.sign;
    _carryOn = carryOn;
    _spring.value = extent;
    _spring
        .animateWith(_physics.coast(extent, velocity))
        .then((_) => _endGlide());
  }

  /// Rests the sheet where its glide stopped.
  void _endGlide() {
    final glidingIn = _glidingIn;
    _glidingIn = null;
    _carryOn = null;
    final now = _ranges.firstWhereOrNull((r) => r.range == glidingIn);
    if (now == null) {
      _settle(0);
      return;
    }
    final within = extent.clamp(now.lower, now.upper);
    if ((within - extent).abs() < _epsilon) {
      _restWithin(now, extent);
    } else {
      // Stopped just short of the range it was gliding into: eases on to its end.
      _springTo(_restIn(now, within), within, 0);
    }
  }

  /// The range the sheet is gliding to a stop in.
  SheetRange? _glidingIn;

  /// Which way the sheet is gliding into that range from outside it, 1 up or -1 down,
  /// or 0 if the glide began within the range.
  double _glidingFrom = 0;

  /// Where the sheet rests at [extent] within [range]: at the anchor there, if it's at
  /// an end with one.
  _Rest _restIn(ResolvedRange range, double extent) {
    final anchor = _anchors.firstWhereOrNull(
      (a) => (a.extent - extent).abs() < _epsilon,
    );
    return anchor != null
        ? _AtAnchor(anchor.anchor)
        : _InRange(range.range, range.fractionOf(extent));
  }

  /// Rests the sheet at [extent] within [range], or at the anchor there if it's at one
  /// of its ends.
  void _restWithin(ResolvedRange range, double extent) {
    final extentInRange = extent.clamp(range.lower, range.upper);
    final anchor = _anchors.firstWhereOrNull(
      (a) => (a.extent - extentInRange).abs() < _epsilon,
    );
    if (anchor != null) {
      _restAt(anchor);
    } else {
      _restOn(
        _InRange(range.range, range.fractionOf(extentInRange)),
        extentInRange,
      );
    }
  }

  /// Where the sheet is springing to, and the extent the spring heads for.
  _Rest? _settlingTo;
  double _settlingExtent = 0;

  void _settleOn(ResolvedAnchor target, double velocity) =>
      _springTo(_AtAnchor(target.anchor), target.extent, velocity);

  /// Springs the sheet to rest at [target], [to] up.
  void _springTo(_Rest target, double to, double velocity) {
    _wheelSettle?.cancel();
    _glidingIn = null;
    _carryOn = null;
    if ((extent - to).abs() < _epsilon && velocity.abs() < 1) {
      _spring.stop();
      _settlingTo = null;
      _restOn(target, to);
      return;
    }
    _phase = _Phase.settling;
    _rest = null;
    _settlingTo = target;
    _settlingExtent = to;
    final simulation = SpringSimulation(
      _physics.spring,
      extent,
      to,
      velocity,
      tolerance: const Tolerance(distance: 0.5, velocity: 10),
    );
    _spring.value = extent;
    _spring.animateWith(simulation).then((_) {
      _settlingTo = null;
      // Where it is now, should it have moved on the last frame.
      _restOn(target, target.extentIn(_anchors, _ranges) ?? to);
    });
  }

  void _restAt(ResolvedAnchor anchor) =>
      _restOn(_AtAnchor(anchor.anchor), anchor.extent);

  void _restOn(_Rest rest, double extent) {
    _phase = _Phase.idle;
    _rest = rest;
    _set(extent);
  }

  void _handleSpringTick() {
    switch (_phase) {
      case _Phase.settling:
        _set(_spring.value.clamp(0.0, _maxExtent));
      case _Phase.coasting:
        final value = _spring.value;
        if ((value - _coastingExtent) * _coastingDirection >= 0) {
          _arrive(_spring.velocity);
        } else {
          _set(value.clamp(0.0, _maxExtent));
        }
      case _Phase.gliding:
        // Within the range, should its ends have moved since the glide began: but for
        // a glide into it from outside, which is still on its way to the nearer end.
        final range = _ranges.firstWhereOrNull((r) => r.range == _glidingIn);
        final value = _spring.value;
        if (range == null) {
          _set(value);
          break;
        }
        final clamped = clampDouble(
          value,
          _glidingFrom > 0 ? math.min(range.lower, value) : range.lower,
          _glidingFrom < 0 ? math.max(range.upper, value) : range.upper,
        );
        _set(clamped);
        final carryOn = _carryOn;
        if (carryOn != null && value >= _max - _epsilon) {
          // At the top: the content scrolls on from here.
          final velocity = _spring.velocity;
          _spring.stop();
          _glidingIn = null;
          _carryOn = null;
          _restWithin(range, range.upper);
          carryOn(velocity);
        } else if (value != clamped) {
          // Carried out to an end with no anchor past it, or right across a range it
          // glided into to its far end. At the top of the screen it stops; anywhere
          // else it runs on past the end with the speed it has, and springs back, as
          // content scrolled past its end does.
          final velocity = _spring.velocity;
          _spring.stop();
          if (clamped >= _maxExtent - _epsilon) {
            _endGlide();
          } else {
            _glidingIn = null;
            _springTo(_restIn(range, clamped), clamped, velocity);
          }
        }
      case _Phase.idle || _Phase.held || _Phase.transition:
        break;
    }
  }

  void _set(double extent) {
    if (extent == _extent) return;
    _extent = extent;
    notifyListeners();
  }

  /// Takes the current page's [anchors] and [ranges], following where the sheet rests
  /// if it moved.
  void _setAnchors(
    List<ResolvedAnchor> anchors,
    double maxExtent, {
    List<ResolvedRange> ranges = const [],
    double floor = 0,
    bool draggable = true,
    _Rest? initial,
  }) {
    _draggable = draggable;
    _initial = initial;
    _anchors = anchors;
    _ranges = ranges;
    _maxExtent = maxExtent;
    _floor = floor;
    final awaited = _placeOf(_awaited);
    if (awaited != null && !isTransitioning) {
      _awaited = null;
      _springTo(
        awaited.$1,
        awaited.$2,
        _phase == _Phase.settling ? _spring.velocity : 0,
      );
      return;
    }
    if (_asked case final asked?) {
      // Asked for before this frame laid the page out. Where the page has it now is
      // where to go, from where the sheet is and at its speed: the spring hasn't moved
      // it yet.
      if (_placeOf(asked) case (final rest, final to)?) {
        final settling = _phase == _Phase.settling;
        final headed =
            settling &&
            _settlingTo == rest &&
            (_settlingExtent - to).abs() <= _epsilon;
        if (!headed) _springTo(rest, to, settling ? _spring.velocity : 0);
        return;
      }
      // The page hasn't got it after all: it's waited for, as if asked for now, and the
      // sheet goes on from where it was headed, which is gone.
      _asked = null;
      _awaited = asked;
    }
    if (_phase == _Phase.settling) {
      // Springing to an anchor that moved (as when the keyboard hides): spring on to
      // where it is now, from where the sheet is and at its speed.
      final target = _settlingTo;
      final moved = target?.extentIn(_anchors, _ranges);
      if (target != null && moved == null && _anchors.isNotEmpty) {
        // It's gone: spring to the nearest instead.
        _settleOn(
          _anchors[_physics.target(_anchors, extent, 0)],
          _spring.velocity,
        );
      } else if (target != null &&
          moved != null &&
          (moved - _settlingExtent).abs() > _epsilon) {
        _springTo(target, moved, _spring.velocity);
      }
      return;
    }
    if (_phase == _Phase.coasting) {
      // Coasting to an anchor that moved: on to where it is now, or settle from here
      // if it's gone.
      final now = _coastingTo?.extentIn(_anchors, _ranges);
      if (now != null) {
        _coastingExtent = now;
      } else {
        final velocity = _spring.velocity;
        _spring.stop();
        _coastingTo = null;
        _settle(velocity);
      }
      return;
    }
    if (_phase == _Phase.gliding) {
      // Gliding within a range that's gone: settle from here instead.
      if (!_ranges.any((r) => r.range == _glidingIn)) {
        final velocity = _spring.velocity;
        _spring.stop();
        _glidingIn = null;
        _carryOn = null;
        _settle(velocity);
      }
      return;
    }
    if (_phase != _Phase.idle) return;
    final rest = _rest;
    if (rest == null) return;
    if (rest.extentIn(_anchors, _ranges) case final resting?) {
      _set(resting);
    } else if (_anchors.isNotEmpty) {
      // Where it rested is gone: spring to the nearest anchor.
      _settleOn(_anchors[_physics.target(_anchors, extent, 0)], 0);
    }
  }

  /// Hands the sheet to a page transition, which moves it with [_follow].
  void _beginTransition() {
    _asked = null;
    _spring.stop();
    _wheelSettle?.cancel();
    _glidingIn = null;
    _carryOn = null;
    _phase = _Phase.transition;
    _rest = null;
  }

  void _follow(double extent) {
    if (isTransitioning) _set(extent);
  }

  /// Takes the sheet back from a page transition, resting it at [rest] if the current
  /// page has it, or settling on the nearest anchor otherwise.
  void _endTransition(_Rest? rest) {
    if (!isTransitioning) return;
    _phase = _Phase.idle;
    _collapsingArrival = false;
    final awaited = _placeOf(_awaited);
    _awaited = null;
    final target = rest?.extentIn(_anchors, _ranges);
    _arriving = true;
    try {
      if (awaited != null) {
        _springTo(awaited.$1, awaited.$2, 0);
      } else if (rest != null && target != null) {
        _restOn(rest, target);
      } else {
        _settle(0);
      }
    } finally {
      _arriving = false;
    }
  }

  /// Whether the sheet is coming to rest on a page just arrived at, as a transition
  /// ends: what [SheetContent.onCollapsed] leaves out.
  bool _arriving = false;

  /// Places the sheet at [rest], [extent] up, before it has been shown.
  void _place(_Rest rest, double extent) {
    if (hasExtent || _phase != _Phase.idle) return;
    _restOn(rest, extent);
  }

  /// Keep the current height if it falls within one of this page's ranges.
  _InRange? _positionIn(List<ResolvedRange> ranges) {
    final range = ranges.firstWhereOrNull((r) => r.contains(extent));
    return range == null
        ? null
        : _InRange(range.range, range.fractionOf(extent));
  }

  /// Where the sheet would rest among a page's [anchors] and [ranges] from where it is
  /// now: within a range it's in, or else at the nearest anchor. For remembering where a
  /// page was left.
  _Rest? _restFor(List<ResolvedAnchor> anchors, List<ResolvedRange> ranges) {
    if (anchors.isEmpty) return null;
    final nearest = anchors[_physics.target(anchors, extent, 0)];
    if ((nearest.extent - extent).abs() >= _epsilon) {
      final position = _positionIn(ranges);
      if (position != null) return position;
    }
    return _AtAnchor(nearest.anchor);
  }

  /// Where the sheet rests, or would rest from where it is, on the current page.
  _Rest? get _currentRest => _rest ?? _restFor(_anchors, _ranges);

  @override
  void dispose() {
    _asked = null;
    _wheelSettle?.cancel();
    _spring.dispose();
    _collapsed.dispose();
    super.dispose();
  }
}
