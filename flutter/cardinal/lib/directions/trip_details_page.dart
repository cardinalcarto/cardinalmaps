/// A transit journey in detail, as a page pushed over the directions page.
library;

import 'dart:async';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../go/go_auto_start.dart';
import '../go/go_start.dart';
import '../sheet/sheet.dart';
import '../units.dart';
import 'connections.dart';
import 'followed_journey.dart';
import 'route_source.dart';
import 'transit_details.dart';
import 'trip_buttons.dart';

/// What Trip details is opened on: the journey it shows, held for it alone, and the
/// app's `unitSystem` setting as whoever opens it follows it, so it shows its distances
/// from its first frame.
@immutable
class TripDetails {
  const TripDetails({required this.journey, required this.units});

  final FollowedJourney journey;
  final ValueListenable<UnitSystem> units;
}

/// [journey], pushed over the directions page: when it leaves and arrives, its
/// timeline, and its legs from top to bottom, with each ride's departures to choose
/// from. It follows the journey as its holder does ([FollowedJourney]), which is held
/// for this page alone and closed as it leaves. Go mode's journey is never shown here:
/// go mode's screen shows it.
///
/// While a finger is down anywhere in the window, the page holds the journey
/// ([FollowedJourney.hold]), so a newer plan waits until none is.
///
/// | In | When | Then |
/// |---|---|---|
/// | opening | | the journey from its top, the sheet at 40% so the map shows it |
/// | showing the journey | a departure is chosen | the rest of the journey re-timed, nothing above the departure moving |
/// | showing the journey | the leg of a departure chosen arrives | its stops listed, its line on the map |
/// | showing the journey | back | the directions page, the sheet and its list where they were left |
/// | showing the journey | Go | go mode follows it, with the departures chosen, and its screen takes the place of directions and this page ([startGo]); with go mode following another journey, only once the rider says to end that one |
/// | showing the journey, on screen, go mode idle | the rider boards one of its rides, by go mode's rule | "Looks like you boarded the 44", Go and Change line, starting go mode riding it ([GoAutoStart]); backing out, never again this session |
/// | showing the journey, a finger down anywhere | a newer plan, whoever gives it | held until no finger is down ([FollowedJourney.hold]), then shown as below |
/// | showing the journey | transit planned again, the new plan with this journey | the same journey as that plan has it: its times and timeline ease to the new ones, the departures chosen kept, what's open of its stops still open |
/// | showing the journey | transit planned again, the new plan with a journey of the departures taken | that journey, as the same journey planned again is shown: the departures taken kept, "Suggested" cross-fading onto their tiles, no row coming, going or changing height; the list under it selects it, the map staying where it is |
/// | showing the journey | transit planned again without this journey | the same journey as it was: each ride's tiles those last looked up between its two stops, if any were, and otherwise those the new plan lists between them, or as they were; the departures chosen kept while they're listed and can be made; times and timeline ease to what that makes |
/// | showing a journey the plan hasn't | a ride's departures looked up arrive, once no finger is down and a moment after | its tiles are those, as a newer list is shown: the departures chosen kept while they're listed and can be made, times and timeline easing; no row comes or goes, and none changes height but a title that needs more room at the roomier text sizes |
/// | showing a journey the plan hasn't, every departure of the first ride gone | departures still to come are looked up, once no finger is down and a moment after | the journey again: "No departures left" cross-fades to when to go, the notice under the tiles to how the departure taken runs, the rides after get their times and departures back, the timeline as that makes it |
/// | showing the journey | the clock passes the last moment the rider can make one of the first ride's departures, once no finger is down and a moment after | its tile turns Missed; if it was taken, the journey is re-timed onto the departure it can make that arrives first, its times, timeline and the map following |
/// | showing the journey | the first ride's last departure is missed so | every departure gone: "No departures left" over when it last left, every tile of the first ride Missed with a notice under them, the rides after without times or departures, the timeline as the plan had it |
/// | showing the journey | a ride comes to have no connection, or to follow one without (by the clock, or a choice) | its wait row says nothing, with no icon, or only "Change at" where it's a change, cross-fading, its height and the rail through it the same; its boarding and alighting stops' times fade out, their room kept; and back as it gets one |
/// | showing the journey, at the roomier text sizes | a newer list or plan drops a ride's longest headsign, or brings a longer one | its title keeps the room it had; it grows for a longer one as that list is shown, once no finger is down, and never shrinks while the page is open |
///
/// Whether a ride has a wait row is decided as it's first shown, from the plan's wait
/// and how many of the departures it lists run, and holds for the opening, so no row
/// comes or goes above a ride's departures whatever the clock, a choice or a newer
/// list does.
/// | showing the journey | the journey closed by the directions page under it, as when transit is asked again for a changed trip | the directions page, as for back |
/// | showing the journey, a newer plan held or not | taken away with the directions page under it, without back (as Settings opens) | gone with it, the journey closed first and any plan held dropped |
///
/// The notice under the first ride's tiles says "No more departures today" when the
/// last of them that runs is the day's last between its stops, and "No departures
/// left" otherwise.
///
/// From the 40% anchor up the sheet rests wherever it's let go, and a fling up carries
/// on into scrolling the journey, so reading through it is one long scroll.
class TripDetailsPage extends StatefulWidget {
  const TripDetailsPage({
    super.key,
    required this.journey,
    required this.units,
  });

  /// The journey, held for this page alone: the directions page under it gives it
  /// newer plans, and leaving this page closes it.
  final FollowedJourney journey;

  /// The app's `unitSystem` setting, as whoever opened this page follows it.
  final ValueListenable<UnitSystem> units;

  @override
  State<TripDetailsPage> createState() => _TripDetailsPageState();
}

class _TripDetailsPageState extends State<TripDetailsPage> {
  /// Low enough for the map to show the journey's shape.
  static const _lower = SheetAnchor.fraction(0.4);

  static const _range = SheetRange(
    _lower,
    SheetAnchor.full(),
    carriesIntoScroll: true,
  );

  /// How often "Go in" and the like are shown again, as the directions page does.
  static const _tick = Duration(seconds: 30);

  /// What's shown: the journey, or, once it's closed and this page is on its way out,
  /// the journey as it last was.
  late ConnectionChain _shown = widget.journey.chain;

  /// Whether this page has been popped, or is popping itself.
  bool _leaving = false;

  /// Whether this page is in the tree: not when it's taken away without its back,
  /// with the directions page under it, which closes the journey as it goes.
  bool _active = true;

  Timer? _clock;

  /// The fingers down anywhere in the window, and the journey's hold while any is.
  final _pointers = <int>{};
  VoidCallback? _release;

  late final Listenable _watched = Listenable.merge([
    widget.journey,
    widget.journey.legs,
    widget.units,
  ]);

  @override
  void initState() {
    super.initState();
    _watched.addListener(_changed);
    _clock = Timer.periodic(_tick, (_) {
      if (mounted) setState(() {});
    });
    GestureBinding.instance.pointerRouter.addGlobalRoute(_pointer);
  }

  @override
  void activate() {
    super.activate();
    _active = true;
  }

  @override
  void deactivate() {
    _active = false;
    super.deactivate();
  }

  @override
  void dispose() {
    GestureBinding.instance.pointerRouter.removeGlobalRoute(_pointer);
    _clock?.cancel();
    _watched.removeListener(_changed);
    // Closed before the hold is let go of, so a plan held for a finger still down
    // is dropped, not followed by a page on its way out.
    widget.journey.close();
    _release?.call();
    _release = null;
    super.dispose();
  }

  /// A finger went down or lifted, anywhere: the journey is held while any is down.
  void _pointer(PointerEvent event) {
    if (event is PointerDownEvent) {
      _pointers.add(event.pointer);
      _release ??= widget.journey.hold();
    } else if (event is PointerUpEvent || event is PointerCancelEvent) {
      _pointers.remove(event.pointer);
      if (_pointers.isNotEmpty) return;
      final release = _release;
      _release = null;
      release?.call();
    }
  }

  void _changed() {
    final journey = widget.journey;
    if (!journey.closed) {
      setState(() => _shown = journey.chain);
      return;
    }
    // Closed by the directions page under it: back to what's under this page,
    // unless both are being taken away.
    if (_leaving || !_active) return;
    _leaving = true;
    context.pop();
  }

  /// Go on the journey as it's shown, with the departures chosen: go mode follows it,
  /// and its screen takes the place of directions and this page ([startGo]).
  void _go() {
    final journey = widget.journey;
    if (journey.closed) return;
    unawaited(
      startGo(
        context,
        chain: journey.chain,
        destination: journey.to.point,
        access: journey.access,
        startName: journey.from.label,
        destinationName: journey.to.label,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final journey = widget.journey;
    final units = widget.units.value.onDevice;
    final now = DirectionsScope.of(context).clock();
    final chain = _shown;
    return PopScope(
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) return;
        _leaving = true;
        widget.journey.close();
      },
      child: GoAutoStart(
        journey: journey,
        child: SheetContent(
          anchors: const [_lower],
          freeRanges: const [_range],
          footer: TripButtons.go(onGo: _go),
          slivers: [
            SliverToBoxAdapter(
              child: JourneyHeader(
                chain: chain,
                now: now,
                onBack: () => context.pop(),
              ),
            ),
            JourneyItinerary(
              chain: chain,
              fetched: [
                for (final choice in chain.rides)
                  journey.legs.legOf(choice, journey.access),
              ],
              onSelect: journey.select,
              start: journey.from.label,
              destination: journey.to.label,
              units: units,
              access: journey.access,
              now: now,
            ),
          ],
        ),
      ),
    );
  }
}
