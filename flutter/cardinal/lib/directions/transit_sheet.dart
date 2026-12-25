/// What the directions sheet's transit views share: the small pieces both the list of
/// journeys and a journey's details use.
///
/// The look follows Murena Maps, with less padding.
library;

import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import 'format.dart';
import 'transit_plan.dart';

IconData accessIcon(TransitAccess access) => switch (access) {
  TransitAccess.walking => Icons.directions_walk,
  TransitAccess.cycling => Icons.directions_bike,
  TransitAccess.wheelchair => Icons.accessible,
};

IconData streetIcon(String mode) => switch (mode) {
  'cycling' => Icons.directions_bike,
  'wheelchair' => Icons.accessible,
  _ => Icons.directions_walk,
};

/// What a street leg is called: the same words as the menu of ways to get to stops.
String streetVerb(String mode) => switch (mode) {
  'cycling' => TransitAccess.cycling.label,
  'wheelchair' => TransitAccess.wheelchair.label,
  _ => TransitAccess.walking.label,
};

IconData vehicleIcon(VehicleKind kind) => switch (kind) {
  VehicleKind.bus => Icons.directions_bus,
  VehicleKind.tram => Icons.tram,
  VehicleKind.subway => Icons.subway,
  VehicleKind.rail => Icons.train,
  VehicleKind.ferry => Icons.directions_boat,
  VehicleKind.cableway => Icons.airline_seat_recline_normal,
  VehicleKind.other => Icons.directions_transit,
};

/// What to say when a plan has no journeys.
String noJourneysMessage(TransitPlan plan, TransitAccess access) {
  final getting = switch (access) {
    TransitAccess.walking => 'walking',
    TransitAccess.cycling => 'cycling',
    TransitAccess.wheelchair => 'wheelchair',
  };
  return switch (plan.noJourneysReason) {
    NoJourneysReason.noAccess => 'No stops within $getting range of the start',
    NoJourneysReason.noEgress =>
      'No stops within $getting range of the destination',
    NoJourneysReason.moreWalkingThanDirect =>
      access == TransitAccess.wheelchair
          ? 'Going directly requires less rolling'
          : 'Going directly requires less walking',
    NoJourneysReason.slowerThanDirect =>
      plan.directSeconds != null
          ? 'Going there directly is faster '
                '(${formatDuration(plan.directSeconds!.toDouble())})'
          : 'Going there directly is faster',
    _ => 'No transit leaves in the next hour for this trip',
  };
}

Color liveColor(ThemeData theme) => theme.brightness == Brightness.dark
    ? const Color(0xff7fd99a)
    : const Color(0xff1b7a3a);

/// The colors of something to take note of that isn't an error, such as a stop that
/// has moved or a service alert: a notice's fill, the text and icons on it, and an
/// icon on the surface.
({Color container, Color onContainer, Color icon}) warningColors(
  ThemeData theme,
) => theme.brightness == Brightness.dark
    ? const (
        container: Color(0xff4a3600),
        onContainer: Color(0xffffdf9e),
        icon: Color(0xfff0bd5a),
      )
    : const (
        container: Color(0xfffdf0d8),
        onContainer: Color(0xff4a2e00),
        icon: Color(0xff8a5300),
      );

/// A clock time as the rider's settings show it, at a stop's UTC offset if it's known.
String clock(BuildContext context, DateTime time, {int? utcOffset}) {
  final local = utcOffset == null
      ? time.toLocal()
      : time.toUtc().add(Duration(seconds: utcOffset));
  return MaterialLocalizations.of(context).formatTimeOfDay(
    TimeOfDay(hour: local.hour, minute: local.minute),
    alwaysUse24HourFormat: MediaQuery.alwaysUse24HourFormatOf(context),
  );
}

/// The offset of the first stop the journey visits, for its times.
int? journeyUtcOffset(Journey journey) =>
    journey.rides.firstOrNull?.boarding.utcOffset;

/// How a ride's departure stands against its schedule.
({String text, Color color, bool live}) rideStatus(
  ThemeData theme,
  TransitLeg ride,
) {
  final muted = theme.colorScheme.onSurfaceVariant;
  if (!ride.realtime) return (text: 'Scheduled', color: muted, live: false);
  if (ride.tripState == 'added' || ride.tripState == 'replaced') {
    return (text: 'Live · changed trip', color: liveColor(theme), live: true);
  }
  final delay = ride.boarding.departureDelay ?? ride.delaySeconds ?? 0;
  final minutes = (delay.abs() / 60).round();
  if (minutes == 0) {
    return (text: 'Live · on time', color: liveColor(theme), live: true);
  }
  if (delay > 0) {
    return (
      text: 'Live · $minutes min late',
      color: theme.colorScheme.error,
      live: true,
    );
  }
  return (
    text: 'Live · $minutes min early',
    color: liveColor(theme),
    live: true,
  );
}

/// The text color, `RRGGBB`, for a route's badge of [color]: the feed's [textColor]
/// when it reads on [color] (3:1, as for large or bold text), else white when that
/// reads, as badges have mostly been, and black when it doesn't. Feeds give white on
/// yellow, or no text color at all, and an agency's own pair is overridden too when
/// it falls short. Returns [textColor] unchanged, not normalized, when [color] isn't
/// a color. The app's badges ([routeTextColor]) and the
/// notifications' (`go_outside.dart`) both take it.
String? readableTextColor(String? color, String? textColor) {
  final background = _luminance(color);
  if (background == null) return textColor;
  double contrast(double a) {
    final (hi, lo) = a > background ? (a, background) : (background, a);
    return (hi + 0.05) / (lo + 0.05);
  }

  final text = _luminance(textColor);
  if (text != null && contrast(text) >= 3) return textColor!.toUpperCase();
  return contrast(1) >= 3 ? 'FFFFFF' : '000000';
}

/// [rrggbb]'s relative luminance, as WCAG has it; null if it isn't a color.
double? _luminance(String? rrggbb) {
  if (rrggbb == null || !RegExp(r'^[0-9a-fA-F]{6}$').hasMatch(rrggbb)) {
    return null;
  }
  final value = int.parse(rrggbb, radix: 16);
  double channel(int shift) {
    final c = ((value >> shift) & 0xff) / 255;
    return c <= 0.04045
        ? c / 12.92
        : math.pow((c + 0.055) / 1.055, 2.4).toDouble();
  }

  return 0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0);
}

Color? parseRouteColor(String? rrggbb) {
  if (rrggbb == null || !RegExp(r'^[0-9a-fA-F]{6}$').hasMatch(rrggbb)) {
    return null;
  }
  return Color(0xff000000 | int.parse(rrggbb, radix: 16));
}

/// A moved stop, beside the walk to or from it: the agency only says where it went in
/// words.
class StopMovedBanner extends StatelessWidget {
  const StopMovedBanner({super.key, required this.notice, this.full = true});

  final StopMovedNotice notice;

  /// Whether to show the alert's whole description, not just its header.
  final bool full;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final warning = warningColors(theme);
    final name = notice.stopName ?? 'This stop';
    final header = notice.header;
    final description = notice.description;
    return Container(
      margin: const EdgeInsets.only(top: 6),
      padding: const EdgeInsets.fromLTRB(10, 8, 10, 8),
      decoration: BoxDecoration(
        color: warning.container,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(Icons.wrong_location, size: 18, color: warning.onContainer),
          const SizedBox(width: 8),
          Expanded(
            child: DefaultTextStyle.merge(
              style: TextStyle(color: warning.onContainer),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    '$name has moved',
                    style: theme.textTheme.labelLarge?.copyWith(
                      color: warning.onContainer,
                    ),
                  ),
                  if (header != null)
                    Text(header, style: theme.textTheme.bodySmall),
                  if (full && description != null && description != header)
                    Padding(
                      padding: const EdgeInsets.only(top: 2),
                      child: Text(
                        description,
                        style: theme.textTheme.bodySmall,
                      ),
                    ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class IconLine extends StatelessWidget {
  const IconLine({
    super.key,
    required this.icon,
    required this.text,
    required this.style,
    this.color,
    this.maxLines = 1,
  });

  final IconData icon;
  final String text;
  final TextStyle? style;
  final Color? color;
  final int? maxLines;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(top: 1),
    child: Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.only(top: 1, right: 4),
          child: Icon(
            icon,
            size: 14,
            color: color ?? Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
        Expanded(
          child: Text(
            text,
            style: style,
            maxLines: maxLines,
            overflow: TextOverflow.ellipsis,
          ),
        ),
      ],
    ),
  );
}

class AccessibilityLine extends StatelessWidget {
  const AccessibilityLine({
    super.key,
    required this.accessibility,
    this.boarding = false,
  });

  final Accessibility accessibility;

  /// A selected departure at a stop, rather than a complete leg.
  final bool boarding;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final (icon, text, color) = switch (accessibility) {
      Accessibility.accessible => (
        Icons.accessible,
        boarding ? 'Wheelchair boarding available' : 'Wheelchair accessible',
        liveColor(theme),
      ),
      Accessibility.inaccessible => (
        Icons.not_accessible,
        boarding ? 'No wheelchair boarding' : 'Not wheelchair accessible',
        theme.colorScheme.error,
      ),
      Accessibility.unknown => (
        Icons.accessible,
        boarding ? 'Wheelchair boarding unknown' : 'Wheelchair access unknown',
        theme.colorScheme.onSurfaceVariant,
      ),
    };
    return IconLine(
      maxLines: boarding ? null : 1,
      icon: icon,
      text: text,
      color: color,
      style: theme.textTheme.bodySmall?.copyWith(color: color),
    );
  }
}

/// GTFS-RT's occupancy status, as a rider would say it.
String occupancyText(String status) => switch (status) {
  'empty' => 'Empty',
  'many_seats_available' => 'Many seats',
  'few_seats_available' => 'Few seats',
  'standing_room_only' => 'Standing room only',
  'crushed_standing_room_only' => 'Very full',
  'full' => 'Full',
  'not_accepting_passengers' => 'Not taking riders',
  _ => status.replaceAll('_', ' '),
};
