// ignore: unused_import
import 'package:intl/intl.dart' as intl;

import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class AppLocalizationsEn extends AppLocalizations {
  AppLocalizationsEn([String locale = 'en']) : super(locale);

  @override
  String tripHoursMinutes(int hours, int minutes) {
    return '$hours hr $minutes min';
  }

  @override
  String tripHours(int hours) {
    return '$hours hr';
  }

  @override
  String tripMinutes(int minutes) {
    return '$minutes min';
  }

  @override
  String get tripUnderAMinute => '<1 min';

  @override
  String get navigationRouteOverview => 'Route overview';

  @override
  String get navigationRecenter => 'Recenter';

  @override
  String get navigationMute => 'Mute';

  @override
  String get navigationUnmute => 'Unmute';

  @override
  String get navigationShowSteps => 'Show upcoming maneuvers';

  @override
  String get navigationHideSteps => 'Hide upcoming maneuvers';

  @override
  String navigationExitNumber(String number) {
    return 'Exit $number';
  }

  @override
  String navigationLanes(int active, int total) {
    String _temp0 = intl.Intl.pluralLogic(
      active,
      locale: localeName,
      other: '$active lanes of $total for this maneuver',
      one: '1 lane of $total for this maneuver',
    );
    return '$_temp0';
  }

  @override
  String get navigationSpeedLimitSign => 'SPEED LIMIT';

  @override
  String navigationSpeedLimit(String speed) {
    return 'Speed limit $speed';
  }

  @override
  String get navigationNoSpeedLimit => 'No speed limit';

  @override
  String navigationSpeedKph(String speed) {
    return '$speed km/h';
  }

  @override
  String navigationSpeedMph(String speed) {
    return '$speed mph';
  }

  @override
  String get navigationKph => 'km/h';

  @override
  String get navigationEnd => 'End';

  @override
  String navigationDistanceMiles(String distance) {
    return '$distance mi';
  }

  @override
  String navigationDistanceFeet(String distance) {
    return '$distance ft';
  }

  @override
  String navigationDistanceKilometers(String distance) {
    return '$distance km';
  }

  @override
  String navigationDistanceMeters(String distance) {
    return '$distance m';
  }

  @override
  String get navigationNotificationText => 'Navigating';

  @override
  String get navigationNotificationEnd => 'End';

  @override
  String get navigationEndTestDrive => 'End test drive';

  @override
  String get navigationNotificationChannel => 'Navigation';

  @override
  String goNotificationLeavesIn(String route, int minutes) {
    return '$route leaves in $minutes min';
  }

  @override
  String goNotificationLeavesNow(String route) {
    return '$route leaves now';
  }

  @override
  String goNotificationArrivesIn(String route, int minutes) {
    return '$route arrives in $minutes min';
  }

  @override
  String goNotificationArrivesNow(String route) {
    return '$route is arriving';
  }

  @override
  String goNotificationGetOffInStops(int stops, String stop) {
    String _temp0 = intl.Intl.pluralLogic(
      stops,
      locale: localeName,
      other: '$stops stops',
      one: '1 stop',
    );
    return 'Get off in $_temp0 · $stop';
  }

  @override
  String goNotificationGetOffInMinutes(int minutes, String stop) {
    return 'Get off in $minutes min · $stop';
  }

  @override
  String goNotificationGetOffNow(String stop) {
    return 'Get off at $stop';
  }

  @override
  String goNotificationArriveIn(int minutes) {
    return 'Arrive in $minutes min';
  }

  @override
  String get goNotificationArriveNow => 'Arriving now';

  @override
  String goNotificationStreet(String mode, int minutes, String place) {
    String _temp0 = intl.Intl.selectLogic(mode, {
      'cycling': 'Cycle',
      'wheelchair': 'Go',
      'other': 'Walk',
    });
    return '$_temp0 $minutes min to $place';
  }

  @override
  String goNotificationToSpare(String line, int minutes) {
    return '$line · $minutes min to spare';
  }

  @override
  String goNotificationAt(String stop, String time) {
    return '$stop · $time';
  }

  @override
  String goNotificationLate(String line, int minutes) {
    return '$line, $minutes min late';
  }

  @override
  String goNotificationEarly(String line, int minutes) {
    return '$line, $minutes min early';
  }

  @override
  String goNotificationOnTime(String line) {
    return '$line, on time';
  }

  @override
  String goNotificationRiding(String headsign, int minutes, String time) {
    return '$headsign · there in $minutes min, $time';
  }

  @override
  String goNotificationNextStop(String stop) {
    return 'Next: $stop';
  }

  @override
  String goNotificationThen(String line, String step) {
    return '$line, then $step';
  }

  @override
  String goNotificationThenStreetToRide(
    String mode,
    int minutes,
    String route,
  ) {
    String _temp0 = intl.Intl.selectLogic(mode, {
      'cycling': 'cycle',
      'wheelchair': 'go',
      'other': 'walk',
    });
    return '$_temp0 $minutes min to the $route';
  }

  @override
  String goNotificationThenRide(String route) {
    return 'the $route';
  }

  @override
  String goNotificationThenStreetTo(String mode, int minutes, String place) {
    String _temp0 = intl.Intl.selectLogic(mode, {
      'cycling': 'cycle',
      'wheelchair': 'go',
      'other': 'walk',
    });
    return '$_temp0 $minutes min to $place';
  }

  @override
  String goNotificationTight(String route) {
    return 'Tight connection: the $route may leave before you get there';
  }

  @override
  String goNotificationNextLeavesIn(String route, int minutes) {
    return 'Next $route leaves in $minutes min';
  }

  @override
  String goNotificationNextLeavesNow(String route) {
    return 'Next $route leaves now';
  }

  @override
  String goNotificationNextArrivesIn(String route, int minutes) {
    return 'Next $route arrives in $minutes min';
  }

  @override
  String goNotificationNextArrivesNow(String route) {
    return 'Next $route is arriving';
  }

  @override
  String get goNotificationNoMoreToday => 'No more departures today';

  @override
  String goNotificationLeft(String stop, String time) {
    return '$stop · Left $time';
  }

  @override
  String goNotificationRouteLeft(String route, String time) {
    return '$route left at $time';
  }

  @override
  String goNotificationLeaveIn(int minutes) {
    return 'Leave in $minutes min';
  }

  @override
  String goNotificationLeavesAt(String route, String time, String line) {
    return '$route leaves $time · $line';
  }

  @override
  String get goNotificationEnd => 'End trip';

  @override
  String get goNotificationDirections => 'Directions';

  @override
  String goChipMinutes(int minutes) {
    return 'in $minutes min';
  }

  @override
  String get goChipNow => 'now';

  @override
  String goChipStops(int stops) {
    String _temp0 = intl.Intl.pluralLogic(
      stops,
      locale: localeName,
      other: '$stops stops',
      one: '1 stop',
    );
    return '$_temp0';
  }

  @override
  String get goChipNext => 'Next';

  @override
  String get goChipAnswer => 'Answer';

  @override
  String get goAlertChannel => 'Transit alerts';

  @override
  String goAlertApproach(String stop, int minutes) {
    return 'Get off at $stop in $minutes min';
  }

  @override
  String goAlertStopAfter(String headsign, String stop) {
    return '$headsign · the stop after $stop';
  }

  @override
  String get goAlertOnIt => 'I\'m on it';

  @override
  String goAlertStillOn(String route) {
    return 'Still on the $route?';
  }

  @override
  String goAlertPassed(String stop) {
    return 'Your stop was $stop';
  }

  @override
  String get goAlertGotOff => 'I got off';

  @override
  String get goAlertLeave => 'Time to leave';

  @override
  String goAlertLeaveFor(
    String mode,
    int minutes,
    String stop,
    String route,
    String time,
  ) {
    String _temp0 = intl.Intl.selectLogic(mode, {
      'cycling': 'Cycle',
      'wheelchair': 'Go',
      'other': 'Walk',
    });
    return '$_temp0 $minutes min to $stop for the $route at $time';
  }

  @override
  String get goActivityLeaveIn => 'Leave in';

  @override
  String get goActivityMinutesUnit => 'min';

  @override
  String goActivityMinutes(int minutes) {
    return '$minutes min';
  }

  @override
  String goActivityLeaveFor(String route, String time) {
    return 'for the $route at $time';
  }

  @override
  String goActivityLeaveForWalk(
    String route,
    String time,
    int minutes,
    String mode,
  ) {
    String _temp0 = intl.Intl.selectLogic(mode, {
      'cycling': 'by bike',
      'wheelchair': 'to the stop',
      'other': 'walk',
    });
    return 'for the $route at $time · $minutes min $_temp0';
  }

  @override
  String get goBoardedNotNow => 'Not now';

  @override
  String get navigationWaitingForGps => 'Waiting for GPS…';

  @override
  String get navigationOffRoute => 'Off route';

  @override
  String get navigationRerouting => 'Finding a new route…';

  @override
  String get navigationRerouteNoRoute => 'No route from here';

  @override
  String get navigationRerouteOutsideArea => 'Outside the offline area';

  @override
  String get navigationRerouteNoOfflineArea => 'No offline area to route in';

  @override
  String get navigationRerouteFailed => 'Couldn\'t find a new route';

  @override
  String get navigationRerouteRetrying => 'Will keep trying';

  @override
  String get navigationLocationOff => 'Location is off';

  @override
  String get navigationLocationOffDetail => 'Turn it on to keep navigating';

  @override
  String get navigationLocationDenied => 'Location is turned off for Cardinal';

  @override
  String get navigationLocationDeniedDetail => 'Allow it to keep navigating';

  @override
  String get navigationLocationFailed => 'Your location stopped updating';

  @override
  String get navigationOpenSettings => 'Open settings';

  @override
  String get navigationTryAgain => 'Try again';

  @override
  String get navigationGpsLost => 'GPS signal lost';

  @override
  String get navigationArrived => 'You\'ve arrived';

  @override
  String directionsVia(String roads) {
    return 'via $roads';
  }

  @override
  String listTwo(String first, String second) {
    return '$first and $second';
  }

  @override
  String listStart(String first, String rest) {
    return '$first, $rest';
  }

  @override
  String listMiddle(String first, String rest) {
    return '$first, $rest';
  }

  @override
  String listEnd(String first, String last) {
    return '$first, and $last';
  }

  @override
  String get mapCreditsShow => 'Show map credits';

  @override
  String get mapCreditsHide => 'Hide map credits';

  @override
  String get mapCreditsTraffic => 'Traffic data courtesy of ODOT';

  @override
  String get longTripTitle => 'Get long-distance directions?';

  @override
  String get longTripMessage =>
      'Trips this long take a lot of computing power to plan.';

  @override
  String longTripModes(String limit) {
    return 'Beyond $limit, only driving and transit directions are available.';
  }

  @override
  String get longTripContinue => 'Continue';

  @override
  String get longTripCancel => 'Cancel';

  @override
  String get carDestinations => 'Destinations';

  @override
  String get carSavedPlaces => 'Saved places';

  @override
  String get carUnsupportedDirections =>
      'Can\'t use those directions. Ask for a single driving destination.';

  @override
  String get carDestinationNotFound => 'Couldn\'t find that place';

  @override
  String get carReplaceDestination => 'Replace destination?';

  @override
  String get carAllowLocation =>
      'When safely parked, allow precise location for Cardinal on your phone.';

  @override
  String get carEnableLocation =>
      'When safely parked, turn on location on your phone.';

  @override
  String get carFindingRoute => 'Finding a route…';

  @override
  String get carDirectionsFailed => 'Couldn\'t find a route';
}
