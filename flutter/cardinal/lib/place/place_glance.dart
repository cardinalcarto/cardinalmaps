/// The top of a place's card, as far as its first anchor: the glance. Its title, what
/// it is, where it is, whether it's open now, and what can be done there.
///
/// The glance is drawn from the place as the card first had it, and never from a
/// later, fuller copy (see `PlacePage`): a map pin's card shows what the tile carried
/// from the first frame, and the geocoder's answer only fills in the sections below,
/// so nothing in the glance moves or changes size under a finger once it's shown.
///
/// | Part        | From                                                         |
/// |-------------|--------------------------------------------------------------|
/// | Title       | [placeTitle]: the name, else the kind ("Viewpoint")          |
/// | Kind line   | the kind's badge in its color, then [kindLine]               |
/// | Where       | [placeSubtitle]: the street address, else city and region    |
/// | Open now    | `opening_hours`, if it can be read; nothing otherwise        |
/// | Actions     | Directions, Call and Website when known, and Save            |
library;

import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoActivityIndicator, CupertinoIcons;
import 'package:material_ui/material_ui.dart';
import 'package:share_plus/share_plus.dart';

import '../directions/transit_sheet.dart' show liveColor, warningColors;
import '../geocoder/address.dart';
import '../share_links.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/glass.dart';
import '../ui/symbols.dart';
import '../ui/toast.dart';
import 'kinds.dart';
import 'opening_hours.dart';
import 'place_links.dart';

/// One of the glance's actions.
@immutable
class PlaceAction {
  const PlaceAction({
    required this.icon,
    required this.label,
    required this.onPressed,
    this.filled = false,
    this.roomFor = const [],
  });

  final IconData icon;
  final String label;

  /// Other labels it may change to, which it keeps room for (see
  /// [AppActionButton.roomFor]).
  final List<String> roomFor;

  /// Null while it can't be done yet, as Save while Saved is still being read.
  final VoidCallback? onPressed;

  /// Whether it's the one main action, filled with the accent.
  final bool filled;
}

/// On iOS the title and controls stay in reach when the card scrolls. Let the
/// full name set the scroll extent, even when it wraps over several lines.
class PlaceTitleBar extends StatelessWidget {
  const PlaceTitleBar({super.key, required this.place, required this.onClose});

  final Place place;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final link = sharePlaceLink(place);
    final title = placeTitle(place);
    final text = Theme.of(context).textTheme;
    const padding = EdgeInsets.fromLTRB(16, 4, 8, 4);
    final compact = text.titleMedium!;
    final line =
        MediaQuery.textScalerOf(context).scale(compact.fontSize!) *
        (compact.height ?? 1);
    final rowHeight = math.max(44.0, line.ceilToDouble());
    final height = rowHeight + padding.vertical;
    // The prototype sizes the sliver. Only the visible title is announced.
    final prototype = ExcludeSemantics(
      child: ConstrainedBox(
        constraints: BoxConstraints(minHeight: height),
        child: Padding(
          padding: padding.add(EdgeInsets.only(right: link == null ? 44 : 88)),
          child: RichText(
            text: TextSpan(text: title, style: text.headlineSmall),
            textScaler: MediaQuery.textScalerOf(context),
          ),
        ),
      ),
    );
    return SliverLayoutBuilder(
      builder: (context, constraints) {
        final offset = constraints.scrollOffset;
        return SliverResizingHeader(
          minExtentPrototype: SizedBox(height: height),
          maxExtentPrototype: prototype,
          child: LayoutBuilder(
            builder: (context, box) {
              // A short title compacts as details slide under it. A wrapped
              // one first scrolls down to its last line.
              final remaining = box.maxHeight - height;
              const travel = 32.0;
              final t = (math.min(offset, travel - remaining) / travel).clamp(
                0.0,
                1.0,
              );
              final floating = offset > 0 && remaining == 0;
              final controls = Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (link != null)
                    _ShareButton(link: link, floating: floating),
                  AppCloseButton(onPressed: onClose, floating: floating),
                ],
              );
              final surface = SheetScaffold.viewOf(context).surfaceColor;
              return DecoratedBox(
                decoration: BoxDecoration(
                  gradient: floating
                      ? LinearGradient(
                          begin: Alignment.topCenter,
                          end: Alignment.bottomCenter,
                          stops: const [0, 0.84, 1],
                          colors: [
                            surface,
                            surface,
                            surface.withValues(alpha: 0),
                          ],
                        )
                      : null,
                ),
                child: Padding(
                  padding: padding,
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Expanded(child: _name(title, text, t, rowHeight)),
                      if (floating)
                        AppGlassLayer(child: controls)
                      else
                        controls,
                    ],
                  ),
                ),
              );
            },
          ),
        );
      },
    );
  }

  // Slide the full name upward without rewrapping words at intermediate sizes.
  Widget _name(String title, TextTheme text, double t, double height) {
    Widget line(double position, Text name) => Positioned(
      left: 0,
      right: 0,
      bottom: height * position,
      child: Opacity(
        opacity: 1 - position.abs(),
        child: ConstrainedBox(
          constraints: BoxConstraints(minHeight: height),
          child: Align(
            alignment: Alignment.centerLeft,
            heightFactor: 1,
            child: name,
          ),
        ),
      ),
    );
    return Semantics(
      header: true,
      label: title,
      excludeSemantics: true,
      child: Stack(
        children: [
          if (t < 1) line(t, Text(title, style: text.headlineSmall)),
          if (t > 0)
            line(
              t - 1,
              Text(
                title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: text.titleMedium,
              ),
            ),
        ],
      ),
    );
  }
}

/// The glance: [place]'s header and [actions], or while there's no place, its title
/// ("Place not found" if [missing]) and a progress bar.
class PlaceGlance extends StatelessWidget {
  const PlaceGlance({
    super.key,
    required this.place,
    required this.missing,
    required this.now,
    required this.actions,
    required this.onClose,
  });

  /// The place as the card first had it; null until there's one.
  final Place? place;

  /// Whether no place could be found by the card's ID.
  final bool missing;

  /// The moment open-now is for, on the place's wall clock.
  final DateTime now;
  final List<PlaceAction> actions;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final place = this.place;
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    // PlaceTitleBar draws the name and both controls for a loaded iOS card.
    final pinned = cupertino && place != null;
    final header = Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Expanded(
          child: Padding(
            padding: EdgeInsets.only(top: pinned ? 0 : 2),
            child: place == null
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        missing ? 'Place not found' : '',
                        style: theme.textTheme.headlineSmall,
                      ),
                      if (!missing)
                        Padding(
                          padding: const EdgeInsets.only(top: 8),
                          child: cupertino
                              ? const CupertinoActivityIndicator()
                              : const LinearProgressIndicator(),
                        ),
                    ],
                  )
                : _Header(place: place, now: now),
          ),
        ),
        if (!pinned && place != null)
          if (sharePlaceLink(place) case final link?) _ShareButton(link: link),
        if (!pinned) AppCloseButton(onPressed: onClose),
      ],
    );
    return Padding(
      padding: EdgeInsets.only(top: pinned ? 0 : 4, bottom: 16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: EdgeInsets.fromLTRB(16, 0, pinned ? 16 : 8, 0),
            child: header,
          ),
          if (place != null) ...[
            const SizedBox(height: 12),
            PlaceActionRow(actions: actions),
          ],
        ],
      ),
    );
  }
}

/// The iPad popover needs the rectangle of the button that opened it.
class _ShareButton extends StatelessWidget {
  const _ShareButton({required this.link, this.floating = false});

  final Uri link;
  final bool floating;

  @override
  Widget build(BuildContext context) => AppRoundButton(
    label: 'Share place',
    floating: floating,
    icon: AppSymbols.of(context).share,
    onPressed: () async {
      final box = context.findRenderObject()! as RenderBox;
      try {
        await SharePlus.instance.share(
          ShareParams(
            uri: link,
            sharePositionOrigin: box.localToGlobal(Offset.zero) & box.size,
          ),
        );
      } on Object {
        if (context.mounted) showToast(context, "Couldn't share this place");
      }
    },
  );
}

/// The title, kind line, where line and open-now line.
class _Header extends StatelessWidget {
  const _Header({required this.place, required this.now});

  final Place place;
  final DateTime now;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final muted = theme.textTheme.bodyMedium?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
    final where = placeSubtitle(place);
    final status = openNow(context, place.tags, now);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (!isCupertinoOf(context))
          Text(placeTitle(place), style: theme.textTheme.headlineSmall),
        if (_kindLine(place) case (final kind, final line))
          Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Row(
              children: [
                KindBadge(tags: place.tags, icon: kind.icon),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    line,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: theme.textTheme.bodyMedium,
                  ),
                ),
              ],
            ),
          ),
        if (where != null)
          Padding(
            padding: const EdgeInsets.only(top: 2),
            child: Text(where, style: muted),
          ),
        if (status != null)
          Padding(
            padding: const EdgeInsets.only(top: 2),
            child: Text.rich(status, style: theme.textTheme.bodyMedium),
          ),
      ],
    );
  }

  /// The kind and what its line says: for a named place its kind and cuisine; for
  /// one titled by its kind, who runs it or which way it looks, else that it has no
  /// name. Null for what has no kind (an address, an area).
  static (PlaceKind, String)? _kindLine(Place place) {
    if (place.kind != 'poi') return null;
    final kind = placeKind(place.tags);
    if (kind == null) return null;
    final named = place.name?.isNotEmpty ?? false;
    final line = kindLine(place.tags, named: named);
    return (kind, line ?? (named ? kind.label : 'Unnamed on the map'));
  }
}

/// A place's kind as a small square of its color with its icon, as the pin is drawn.
class KindBadge extends StatelessWidget {
  const KindBadge({
    super.key,
    required this.tags,
    required this.icon,
    this.size = 20,
  });

  final Map<String, String> tags;
  final IconData icon;
  final double size;

  @override
  Widget build(BuildContext context) {
    final brightness = Theme.of(context).brightness;
    final group = kindGroup(tags);
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: group.color(brightness),
        borderRadius: BorderRadius.circular(size * 0.3),
      ),
      alignment: Alignment.center,
      child: Icon(icon, size: size * 0.7, color: group.onColor(brightness)),
    );
  }
}

/// Whether [tags]' place is open at [now], as one line: its state in its color and
/// bold, then when that changes ("Open · until 8 PM"); null if `opening_hours` is
/// missing or can't be read.
TextSpan? openNow(
  BuildContext context,
  Map<String, String> tags,
  DateTime now,
) {
  final hours = PlaceHours.fromTags(tags)?.parsed;
  if (hours == null) return null;
  final status = hours.statusAt(now);
  final (:head, :detail) = statusText(
    status,
    now,
    h24: MediaQuery.alwaysUse24HourFormatOf(context),
  );
  final theme = Theme.of(context);
  final color = switch (status.state) {
    HoursState.open || HoursState.alwaysOpen => liveColor(theme),
    HoursState.closingSoon => warningColors(theme).icon,
    HoursState.closed => theme.colorScheme.error,
  };
  return TextSpan(
    children: [
      TextSpan(
        text: head,
        style: TextStyle(color: color, fontWeight: FontWeight.w600),
      ),
      if (detail != null) TextSpan(text: ' · $detail'),
    ],
  );
}

/// The actions of a place [tags] give, after Directions: Call and Website, when it has
/// a phone number and a website.
List<ContactLink> glanceLinks(Map<String, String> tags) {
  final links = contactLinks(tags);
  return [
    ?links.where((l) => l.kind == LinkKind.phone).firstOrNull,
    ?links.where((l) => l.kind == LinkKind.website).firstOrNull,
  ];
}

/// The glance's actions in a row.
///
/// | Platform | Row                                                                  |
/// |----------|----------------------------------------------------------------------|
/// | iOS      | equal tiles, icon over label, across the card, as Apple's place cards |
/// |          | have, wrapping to more rows at larger text sizes |
/// | Others   | labelled buttons at their own widths, scrolling sideways: at large  |
/// |          | display sizes they don't fit, and icons alone wouldn't say what they do |
class PlaceActionRow extends StatelessWidget {
  const PlaceActionRow({super.key, required this.actions});

  final List<PlaceAction> actions;

  /// The narrowest an iOS tile shares the row at, at the default text size.
  static const _minTile = 72.0;
  static const _gap = 8.0;
  static const _inset = 16.0;

  @override
  Widget build(BuildContext context) {
    final buttons = [
      for (final action in actions)
        AppActionButton(
          kind: action.filled ? AppButtonKind.filled : AppButtonKind.tinted,
          icon: action.icon,
          label: action.label,
          roomFor: action.roomFor,
          onPressed: action.onPressed,
        ),
    ];
    const padding = EdgeInsets.symmetric(horizontal: _inset);
    if (!isCupertinoOf(context)) {
      return SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        padding: padding,
        child: Row(spacing: _gap, children: buttons),
      );
    }
    Widget row(Iterable<Widget> items) => Row(
      spacing: _gap,
      children: [for (final button in items) Expanded(child: button)],
    );
    return Padding(
      padding: padding,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final tile = MediaQuery.textScalerOf(context).scale(_minTile);
          bool fits(int n) => constraints.maxWidth >= tile * n + _gap * (n - 1);
          if (fits(buttons.length)) return row(buttons);
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            spacing: _gap,
            children: fits(2)
                ? [
                    // Give Directions the full first row for three actions.
                    row(buttons.take(buttons.length - 2)),
                    row(buttons.skip(buttons.length - 2)),
                  ]
                : buttons,
          );
        },
      ),
    );
  }
}

/// The icons of the glance's actions on each platform.
({IconData directions, IconData call, IconData website}) actionIcons(
  bool cupertino,
) => cupertino
    ? (
        directions: CupertinoIcons.arrow_turn_up_right,
        call: CupertinoIcons.phone_fill,
        website: CupertinoIcons.globe,
      )
    : (
        directions: Icons.directions,
        call: Icons.call_outlined,
        website: Icons.language,
      );
