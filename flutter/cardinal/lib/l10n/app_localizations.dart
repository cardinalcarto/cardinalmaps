import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:intl/intl.dart' as intl;

import 'app_localizations_en.dart';

// ignore_for_file: type=lint

/// Callers can lookup localized strings with an instance of AppLocalizations
/// returned by `AppLocalizations.of(context)`.
///
/// Applications need to include `AppLocalizations.delegate()` in their app's
/// `localizationDelegates` list, and the locales they support in the app's
/// `supportedLocales` list. For example:
///
/// ```dart
/// import 'l10n/app_localizations.dart';
///
/// return MaterialApp(
///   localizationsDelegates: AppLocalizations.localizationsDelegates,
///   supportedLocales: AppLocalizations.supportedLocales,
///   home: MyApplicationHome(),
/// );
/// ```
///
/// ## Update pubspec.yaml
///
/// Please make sure to update your pubspec.yaml to include the following
/// packages:
///
/// ```yaml
/// dependencies:
///   # Internationalization support.
///   flutter_localizations:
///     sdk: flutter
///   intl: any # Use the pinned version from flutter_localizations
///
///   # Rest of dependencies
/// ```
///
/// ## iOS Applications
///
/// iOS applications define key application metadata, including supported
/// locales, in an Info.plist file that is built into the application bundle.
/// To configure the locales supported by your app, you’ll need to edit this
/// file.
///
/// First, open your project’s ios/Runner.xcworkspace Xcode workspace file.
/// Then, in the Project Navigator, open the Info.plist file under the Runner
/// project’s Runner folder.
///
/// Next, select the Information Property List item, select Add Item from the
/// Editor menu, then select Localizations from the pop-up menu.
///
/// Select and expand the newly-created Localizations item then, for each
/// locale your application supports, add a new item and select the locale
/// you wish to add from the pop-up menu in the Value field. This list should
/// be consistent with the languages listed in the AppLocalizations.supportedLocales
/// property.
abstract class AppLocalizations {
  AppLocalizations(String locale)
    : localeName = intl.Intl.canonicalizedLocale(locale.toString());

  final String localeName;

  static AppLocalizations of(BuildContext context) {
    return Localizations.of<AppLocalizations>(context, AppLocalizations)!;
  }

  static const LocalizationsDelegate<AppLocalizations> delegate =
      _AppLocalizationsDelegate();

  /// A list of this localizations delegate along with the default localizations
  /// delegates.
  ///
  /// Returns a list of localizations delegates containing this delegate along with
  /// GlobalMaterialLocalizations.delegate, GlobalCupertinoLocalizations.delegate,
  /// and GlobalWidgetsLocalizations.delegate.
  ///
  /// Additional delegates can be added by appending to this list in
  /// MaterialApp. This list does not have to be used at all if a custom list
  /// of delegates is preferred or required.
  static const List<LocalizationsDelegate<dynamic>> localizationsDelegates =
      <LocalizationsDelegate<dynamic>>[
        delegate,
        GlobalMaterialLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
      ];

  /// A list of this localizations delegate's supported locales.
  static const List<Locale> supportedLocales = <Locale>[Locale('en')];

  /// How long is left of a trip, in whole hours and minutes, shown while navigating in a narrow space: short forms of hour and minute, the same as the directions sheet's.
  ///
  /// In en, this message translates to:
  /// **'{hours} hr {minutes} min'**
  String tripHoursMinutes(int hours, int minutes);

  /// How long is left of a trip when it's a whole number of hours, as tripHoursMinutes without the minutes.
  ///
  /// In en, this message translates to:
  /// **'{hours} hr'**
  String tripHours(int hours);

  /// How long is left of a trip when it's under an hour, as tripHoursMinutes without the hours.
  ///
  /// In en, this message translates to:
  /// **'{minutes} min'**
  String tripMinutes(int minutes);

  /// How long is left of a trip when it's less than a minute, as the directions sheet shows it.
  ///
  /// In en, this message translates to:
  /// **'<1 min'**
  String get tripUnderAMinute;

  /// The navigation screen's camera button while the map follows you, as its tooltip and spoken label: shows the rest of the trip on the map, flat and north up.
  ///
  /// In en, this message translates to:
  /// **'Route overview'**
  String get navigationRouteOverview;

  /// The navigation screen's camera button once the map shows the route overview or was moved by hand, as its tooltip and spoken label: brings the map back to following you.
  ///
  /// In en, this message translates to:
  /// **'Recenter'**
  String get navigationRecenter;

  /// The navigation screen's button that silences spoken directions, as its tooltip and spoken label, shown while they're being spoken.
  ///
  /// In en, this message translates to:
  /// **'Mute'**
  String get navigationMute;

  /// The navigation screen's button that lets spoken directions be heard again, as its tooltip and spoken label, shown while they're silenced.
  ///
  /// In en, this message translates to:
  /// **'Unmute'**
  String get navigationUnmute;

  /// The handle along the bottom of the navigation screen's maneuver banner, as its spoken label while closed: opens the banner into the list of the trip's maneuvers after the next one.
  ///
  /// In en, this message translates to:
  /// **'Show upcoming maneuvers'**
  String get navigationShowSteps;

  /// The handle at the bottom of the navigation screen's list of upcoming maneuvers, as its spoken label while the list is open: closes the list back into the maneuver banner.
  ///
  /// In en, this message translates to:
  /// **'Hide upcoming maneuvers'**
  String get navigationHideSteps;

  /// The small badge before a navigation maneuver's instruction naming the highway exit to take, as signs number exits. number is the exit's number or numbers as the road signs them, such as 154B or 1A/1B.
  ///
  /// In en, this message translates to:
  /// **'Exit {number}'**
  String navigationExitNumber(String number);

  /// The spoken label of the row of lane arrows under the navigation screen's maneuver banner: how many of the road's lanes can be used for the coming maneuver. active and total are numbers.
  ///
  /// In en, this message translates to:
  /// **'{active, plural, =1{1 lane of {total} for this maneuver} other{{active} lanes of {total} for this maneuver}}'**
  String navigationLanes(int active, int total);

  /// The words on the US-style speed-limit sign on the navigation screen, over the number, in capitals as the road sign has them. They're set on two lines in a narrow white rectangle, so keep them as short as the language's road signs do.
  ///
  /// In en, this message translates to:
  /// **'SPEED LIMIT'**
  String get navigationSpeedLimitSign;

  /// The spoken label of the speed-limit sign on the navigation screen. speed is the limit with its unit, such as 25 mph or 50 km/h.
  ///
  /// In en, this message translates to:
  /// **'Speed limit {speed}'**
  String navigationSpeedLimit(String speed);

  /// The spoken label of the end-of-restrictions sign on the navigation screen, on roads with no speed limit, such as parts of German autobahns.
  ///
  /// In en, this message translates to:
  /// **'No speed limit'**
  String get navigationNoSpeedLimit;

  /// A speed in kilometers per hour, in short form, as the speed-limit sign on the navigation screen gives it. speed is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{speed} km/h'**
  String navigationSpeedKph(String speed);

  /// A speed in miles per hour, in short form, as the speed-limit sign on the navigation screen gives it. speed is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{speed} mph'**
  String navigationSpeedMph(String speed);

  /// The unit under the number on the navigation screen's US-style speed-limit sign where limits are posted in kilometers per hour, as in Canada, in short form.
  ///
  /// In en, this message translates to:
  /// **'km/h'**
  String get navigationKph;

  /// The button at the end of the trip-progress bar that ends turn-by-turn navigation and goes back to directions, as its tooltip and spoken label.
  ///
  /// In en, this message translates to:
  /// **'End'**
  String get navigationEnd;

  /// A distance in miles while navigating, to the next turn or to the destination, in short form. distance is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{distance} mi'**
  String navigationDistanceMiles(String distance);

  /// A distance in feet while navigating, to the next turn or to the destination, in short form. distance is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{distance} ft'**
  String navigationDistanceFeet(String distance);

  /// A distance in kilometers while navigating, to the next turn or to the destination, in short form. distance is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{distance} km'**
  String navigationDistanceKilometers(String distance);

  /// A distance in meters while navigating, to the next turn or to the destination, in short form. distance is the number, already formatted for the language.
  ///
  /// In en, this message translates to:
  /// **'{distance} m'**
  String navigationDistanceMeters(String distance);

  /// The title of the Android notification shown while turn-by-turn navigation is under way, when there's no maneuver to show in it yet.
  ///
  /// In en, this message translates to:
  /// **'Navigating'**
  String get navigationNotificationText;

  /// The action on the Android notification shown while navigating that ends turn-by-turn navigation.
  ///
  /// In en, this message translates to:
  /// **'End'**
  String get navigationNotificationEnd;

  /// End action during an Android Auto simulated drive, on the car screen and notification.
  ///
  /// In en, this message translates to:
  /// **'End test drive'**
  String get navigationEndTestDrive;

  /// The name of the Android notification channel for the notification shown while navigating, as the system's notification settings list it.
  ///
  /// In en, this message translates to:
  /// **'Navigation'**
  String get navigationNotificationChannel;

  /// The title of go mode's Android notification while the rider walks or cycles to the next ride: the route's name, and whole minutes until it leaves. The verb comes before the number.
  ///
  /// In en, this message translates to:
  /// **'{route} leaves in {minutes} min'**
  String goNotificationLeavesIn(String route, int minutes);

  /// The title of go mode's Android notification while the rider walks or cycles to the next ride, in the minute it leaves or once it's due.
  ///
  /// In en, this message translates to:
  /// **'{route} leaves now'**
  String goNotificationLeavesNow(String route);

  /// The title of go mode's Android notification while the rider waits at the stop: the route's name, and whole minutes until its vehicle comes.
  ///
  /// In en, this message translates to:
  /// **'{route} arrives in {minutes} min'**
  String goNotificationArrivesIn(String route, int minutes);

  /// The title of go mode's Android notification while the rider waits at the stop, in the minute the vehicle is due or once it is.
  ///
  /// In en, this message translates to:
  /// **'{route} is arriving'**
  String goNotificationArrivesNow(String route);

  /// The title of go mode's Android notification while riding: stops left, the stop to get off at included, and that stop's name.
  ///
  /// In en, this message translates to:
  /// **'Get off in {stops, plural, =1{1 stop} other{{stops} stops}} · {stop}'**
  String goNotificationGetOffInStops(int stops, String stop);

  /// The title of go mode's Android notification while riding when the stops left aren't known: whole minutes to the stop to get off at, and its name.
  ///
  /// In en, this message translates to:
  /// **'Get off in {minutes} min · {stop}'**
  String goNotificationGetOffInMinutes(int minutes, String stop);

  /// The title of go mode's Android notification while riding, as the vehicle reaches the stop to get off at.
  ///
  /// In en, this message translates to:
  /// **'Get off at {stop}'**
  String goNotificationGetOffNow(String stop);

  /// The title of go mode's Android notification on the way from the last stop to the destination: whole minutes until arriving.
  ///
  /// In en, this message translates to:
  /// **'Arrive in {minutes} min'**
  String goNotificationArriveIn(int minutes);

  /// The title of go mode's Android notification on the way from the last stop to the destination, in the last minute.
  ///
  /// In en, this message translates to:
  /// **'Arriving now'**
  String get goNotificationArriveNow;

  /// A line of go mode's Android notification: how long the walk, bike ride or wheelchair trip left takes, and where to. mode is walking, cycling or wheelchair, and is not shown.
  ///
  /// In en, this message translates to:
  /// **'{mode, select, cycling{Cycle} wheelchair{Go} other{Walk}} {minutes} min to {place}'**
  String goNotificationStreet(String mode, int minutes, String place);

  /// A line of go mode's Android notification: goNotificationStreet's line, then whole minutes left over at the stop before the vehicle leaves.
  ///
  /// In en, this message translates to:
  /// **'{line} · {minutes} min to spare'**
  String goNotificationToSpare(String line, int minutes);

  /// The line of go mode's Android notification while waiting: the stop, and when the vehicle leaves it, as a clock time.
  ///
  /// In en, this message translates to:
  /// **'{stop} · {time}'**
  String goNotificationAt(String stop, String time);

  /// goNotificationAt's line, when real-time data has the vehicle late by whole minutes.
  ///
  /// In en, this message translates to:
  /// **'{line}, {minutes} min late'**
  String goNotificationLate(String line, int minutes);

  /// goNotificationAt's line, when real-time data has the vehicle early by whole minutes.
  ///
  /// In en, this message translates to:
  /// **'{line}, {minutes} min early'**
  String goNotificationEarly(String line, int minutes);

  /// goNotificationAt's line, when real-time data has the vehicle on time.
  ///
  /// In en, this message translates to:
  /// **'{line}, on time'**
  String goNotificationOnTime(String line);

  /// The line of go mode's Android notification while riding: where the vehicle is headed, whole minutes to the stop to get off at, and the clock time it gets there.
  ///
  /// In en, this message translates to:
  /// **'{headsign} · there in {minutes} min, {time}'**
  String goNotificationRiding(String headsign, int minutes, String time);

  /// The expanded line of go mode's Android notification while riding: the next stop the vehicle reaches.
  ///
  /// In en, this message translates to:
  /// **'Next: {stop}'**
  String goNotificationNextStop(String stop);

  /// goNotificationNextStop's line, then what comes after getting off: one of goNotificationThenStreetToRide, goNotificationThenRide or goNotificationThenStreetTo.
  ///
  /// In en, this message translates to:
  /// **'{line}, then {step}'**
  String goNotificationThen(String line, String step);

  /// After getting off, the walk, bike ride or wheelchair trip to the next ride. mode is walking, cycling or wheelchair, and is not shown.
  ///
  /// In en, this message translates to:
  /// **'{mode, select, cycling{cycle} wheelchair{go} other{walk}} {minutes} min to the {route}'**
  String goNotificationThenStreetToRide(String mode, int minutes, String route);

  /// After getting off, the next ride, boarded at the same stop.
  ///
  /// In en, this message translates to:
  /// **'the {route}'**
  String goNotificationThenRide(String route);

  /// After getting off, the walk, bike ride or wheelchair trip to the destination. mode is walking, cycling or wheelchair, and is not shown.
  ///
  /// In en, this message translates to:
  /// **'{mode, select, cycling{cycle} wheelchair{go} other{walk}} {minutes} min to {place}'**
  String goNotificationThenStreetTo(String mode, int minutes, String place);

  /// The line of go mode's Android notification when real-time data has the next ride leaving before the rider can be at its stop.
  ///
  /// In en, this message translates to:
  /// **'Tight connection: the {route} may leave before you get there'**
  String goNotificationTight(String route);

  /// The title of go mode's Android notification while the rider walks or cycles to the next ride, once the departure they planned on has left: the route's name, and whole minutes until the next departure of the same route leaves. Never say they missed it.
  ///
  /// In en, this message translates to:
  /// **'Next {route} leaves in {minutes} min'**
  String goNotificationNextLeavesIn(String route, int minutes);

  /// goNotificationNextLeavesIn in the minute the next departure leaves or once it's due.
  ///
  /// In en, this message translates to:
  /// **'Next {route} leaves now'**
  String goNotificationNextLeavesNow(String route);

  /// The title of go mode's Android notification while the rider waits at the stop, once the departure they planned on has left: the route's name, and whole minutes until the next departure of the same route comes. Never say they missed it.
  ///
  /// In en, this message translates to:
  /// **'Next {route} arrives in {minutes} min'**
  String goNotificationNextArrivesIn(String route, int minutes);

  /// goNotificationNextArrivesIn in the minute the next departure is due or once it is.
  ///
  /// In en, this message translates to:
  /// **'Next {route} is arriving'**
  String goNotificationNextArrivesNow(String route);

  /// The title of go mode's Android notification once the departure the rider planned on has left and the timetable has no later one of the same route for the rest of the service day.
  ///
  /// In en, this message translates to:
  /// **'No more departures today'**
  String get goNotificationNoMoreToday;

  /// The line of go mode's Android notification once the departure the rider planned on has left with none of its route after it: the stop, and the clock time it left. Never say they missed it.
  ///
  /// In en, this message translates to:
  /// **'{stop} · Left {time}'**
  String goNotificationLeft(String stop, String time);

  /// The title of go mode's Android notification once the departure the rider planned on has left and whether later ones of the same route run that day isn't known (the timetable couldn't be looked up): the route's name, and the clock time it left. Say nothing about later service. Never say they missed it.
  ///
  /// In en, this message translates to:
  /// **'{route} left at {time}'**
  String goNotificationRouteLeft(String route, String time);

  /// The title of go mode's Android notification before the rider sets off for their first bus or train: whole minutes until it's time to leave for its stop. The verb comes before the number.
  ///
  /// In en, this message translates to:
  /// **'Leave in {minutes} min'**
  String goNotificationLeaveIn(int minutes);

  /// The line of go mode's Android notification before the rider sets off for their first bus or train: the route's name and the clock time it leaves the stop, then goNotificationStreet's line, perhaps with goNotificationToSpare.
  ///
  /// In en, this message translates to:
  /// **'{route} leaves {time} · {line}'**
  String goNotificationLeavesAt(String route, String time, String line);

  /// The action on go mode's Android notification that ends go mode.
  ///
  /// In en, this message translates to:
  /// **'End trip'**
  String get goNotificationEnd;

  /// The action on go mode's Android notification, while the rider walks or cycles to a stop or the destination, that opens turn-by-turn directions for that walk or ride.
  ///
  /// In en, this message translates to:
  /// **'Directions'**
  String get goNotificationDirections;

  /// The text of the status bar chip of go mode's Android Live Update, beside the vehicle's icon: whole minutes until it leaves, or until arriving on the last walk. About 7 characters fit.
  ///
  /// In en, this message translates to:
  /// **'in {minutes} min'**
  String goChipMinutes(int minutes);

  /// The status bar chip of go mode's Android Live Update in the minute the vehicle leaves or arrives.
  ///
  /// In en, this message translates to:
  /// **'now'**
  String get goChipNow;

  /// The status bar chip of go mode's Android Live Update while riding: stops left. About 7 characters fit.
  ///
  /// In en, this message translates to:
  /// **'{stops, plural, =1{1 stop} other{{stops} stops}}'**
  String goChipStops(int stops);

  /// The status bar chip of go mode's Android Live Update once the stop to get off at is next.
  ///
  /// In en, this message translates to:
  /// **'Next'**
  String get goChipNext;

  /// The status bar chip of go mode's Android Live Update while a question waits on the rider's answer.
  ///
  /// In en, this message translates to:
  /// **'Answer'**
  String get goChipAnswer;

  /// The name of the Android notification channel for go mode's alerts (time to get off, and its questions), as the system's notification settings list it.
  ///
  /// In en, this message translates to:
  /// **'Transit alerts'**
  String get goAlertChannel;

  /// The title of go mode's alert a few minutes before the stop to get off at.
  ///
  /// In en, this message translates to:
  /// **'Get off at {stop} in {minutes} min'**
  String goAlertApproach(String stop, int minutes);

  /// The line of the alert before the stop to get off at: where the vehicle is headed, and the stop before it.
  ///
  /// In en, this message translates to:
  /// **'{headsign} · the stop after {stop}'**
  String goAlertStopAfter(String headsign, String stop);

  /// The action on go mode's alerts that says the rider is aboard the vehicle.
  ///
  /// In en, this message translates to:
  /// **'I\'m on it'**
  String get goAlertOnIt;

  /// The title of go mode's alert when the rider looks to have stayed on past the stop to get off at.
  ///
  /// In en, this message translates to:
  /// **'Still on the {route}?'**
  String goAlertStillOn(String route);

  /// The line of the still-on alert: the stop the rider was to get off at.
  ///
  /// In en, this message translates to:
  /// **'Your stop was {stop}'**
  String goAlertPassed(String stop);

  /// The action on the still-on alert that says the rider got off.
  ///
  /// In en, this message translates to:
  /// **'I got off'**
  String get goAlertGotOff;

  /// The title of go mode's alert when it's time to set off for the stop of the rider's first bus or train.
  ///
  /// In en, this message translates to:
  /// **'Time to leave'**
  String get goAlertLeave;

  /// The line of the time-to-leave alert: how the rider gets to the stop (mode is walking, cycling or wheelchair), whole minutes it takes, the stop, the route's name and the clock time it leaves.
  ///
  /// In en, this message translates to:
  /// **'{mode, select, cycling{Cycle} wheelchair{Go} other{Walk}} {minutes} min to {stop} for the {route} at {time}'**
  String goAlertLeaveFor(
    String mode,
    int minutes,
    String stop,
    String route,
    String time,
  );

  /// On go mode's iOS Live Activity before the rider sets off for their first bus or train: the words before the large number of minutes until it's time to leave for its stop, as in "Leave in 12 min".
  ///
  /// In en, this message translates to:
  /// **'Leave in'**
  String get goActivityLeaveIn;

  /// On go mode's iOS Live Activity: the unit after a large number of minutes, as in "Leave in 12 min".
  ///
  /// In en, this message translates to:
  /// **'min'**
  String get goActivityMinutesUnit;

  /// On go mode's iOS Live Activity, in the compact Dynamic Island before the rider sets off for their first bus or train: whole minutes until it's time to leave for its stop.
  ///
  /// In en, this message translates to:
  /// **'{minutes} min'**
  String goActivityMinutes(int minutes);

  /// On go mode's iOS Live Activity, after "Leave in 12 min": the route's name, and the clock time it leaves the stop.
  ///
  /// In en, this message translates to:
  /// **'for the {route} at {time}'**
  String goActivityLeaveFor(String route, String time);

  /// On go mode's iOS Live Activity, after "Leave in 12 min": the route's name, the clock time it leaves the stop, and the whole minutes it takes to get there (mode is walking, cycling or wheelchair).
  ///
  /// In en, this message translates to:
  /// **'for the {route} at {time} · {minutes} min {mode, select, cycling{by bike} wheelchair{to the stop} other{walk}}'**
  String goActivityLeaveForWalk(
    String route,
    String time,
    int minutes,
    String mode,
  );

  /// On iOS, the cancel action of the dialog that asks, over Trip details, whether the rider boarded a bus or train it noticed them board, beside Go and Change line. Tapping it closes the dialog without starting go mode, and the dialog isn't shown again until the app is next started.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get goBoardedNotNow;

  /// The navigation screen's status card, where the maneuver banner goes, after the trip starts and before the first location fix good enough to start from.
  ///
  /// In en, this message translates to:
  /// **'Waiting for GPS…'**
  String get navigationWaitingForGps;

  /// The navigation screen's status card, where the maneuver banner goes, for the few seconds after you leave the route before a new one is asked for; the app finds the new route by itself.
  ///
  /// In en, this message translates to:
  /// **'Off route'**
  String get navigationOffRoute;

  /// The navigation screen's status card, where the maneuver banner goes, while a new route from where you are is being found, after you left the route.
  ///
  /// In en, this message translates to:
  /// **'Finding a new route…'**
  String get navigationRerouting;

  /// The navigation screen's status card, after a new route couldn't be found because the router knows no way from where you are, as when you're off any road it knows.
  ///
  /// In en, this message translates to:
  /// **'No route from here'**
  String get navigationRerouteNoRoute;

  /// The navigation screen's status card, after a new route couldn't be found because where you are is outside the downloaded offline area's streets.
  ///
  /// In en, this message translates to:
  /// **'Outside the offline area'**
  String get navigationRerouteOutsideArea;

  /// The navigation screen's status card, after a new route couldn't be found because there's no downloaded offline area to find one in.
  ///
  /// In en, this message translates to:
  /// **'No offline area to route in'**
  String get navigationRerouteNoOfflineArea;

  /// The navigation screen's status card, after a new route couldn't be found for any other reason.
  ///
  /// In en, this message translates to:
  /// **'Couldn\'t find a new route'**
  String get navigationRerouteFailed;

  /// The line under the navigation screen's status card that says a new route couldn't be found: the app tries again by itself, every so often, until it finds one or you're back on the route.
  ///
  /// In en, this message translates to:
  /// **'Will keep trying'**
  String get navigationRerouteRetrying;

  /// The navigation screen's status card when the device's location service was turned off during a trip, so there are no more location fixes.
  ///
  /// In en, this message translates to:
  /// **'Location is off'**
  String get navigationLocationOff;

  /// The line under the navigation screen's "Location is off" status card, above its Open settings button.
  ///
  /// In en, this message translates to:
  /// **'Turn it on to keep navigating'**
  String get navigationLocationOffDetail;

  /// The navigation screen's status card when the app's permission to use your location was taken away during a trip.
  ///
  /// In en, this message translates to:
  /// **'Location is turned off for Cardinal'**
  String get navigationLocationDenied;

  /// The line under the navigation screen's "Location is turned off for Cardinal" status card, above its Open settings button.
  ///
  /// In en, this message translates to:
  /// **'Allow it to keep navigating'**
  String get navigationLocationDeniedDetail;

  /// The navigation screen's status card when the device's location service failed or stopped sending fixes during a trip, for a reason it didn't say.
  ///
  /// In en, this message translates to:
  /// **'Your location stopped updating'**
  String get navigationLocationFailed;

  /// The button on the navigation screen's status card for location turned off or not allowed: opens the device's location settings, or the app's settings, to put it right.
  ///
  /// In en, this message translates to:
  /// **'Open settings'**
  String get navigationOpenSettings;

  /// The button on the navigation screen's status card for location that stopped updating: listens for location fixes again.
  ///
  /// In en, this message translates to:
  /// **'Try again'**
  String get navigationTryAgain;

  /// The small indicator under the navigation screen's map buttons when no location fix has come for a few seconds, as in a tunnel; it goes once fixes come again.
  ///
  /// In en, this message translates to:
  /// **'GPS signal lost'**
  String get navigationGpsLost;

  /// The navigation screen's banner at the end of a trip, above the destination's name, until you end the trip.
  ///
  /// In en, this message translates to:
  /// **'You\'ve arrived'**
  String get navigationArrived;

  /// The line under a route's travel time in the directions sheet's list of routes, naming the main roads the route takes. roads is one road's name, or several already joined as a list with listTwo, listStart, listMiddle and listEnd.
  ///
  /// In en, this message translates to:
  /// **'via {roads}'**
  String directionsVia(String roads);

  /// A list of exactly two things, such as two road names, as the language writes one (Unicode CLDR's list pattern for two).
  ///
  /// In en, this message translates to:
  /// **'{first} and {second}'**
  String listTwo(String first, String second);

  /// The start of a list of three or more things: its first thing, then the rest of the list, already joined (Unicode CLDR's list pattern start).
  ///
  /// In en, this message translates to:
  /// **'{first}, {rest}'**
  String listStart(String first, String rest);

  /// The middle of a list of four or more things: one of the things between its first and its last two, then the rest of the list, already joined (Unicode CLDR's list pattern middle).
  ///
  /// In en, this message translates to:
  /// **'{first}, {rest}'**
  String listMiddle(String first, String rest);

  /// The end of a list of three or more things: its last two (Unicode CLDR's list pattern end).
  ///
  /// In en, this message translates to:
  /// **'{first}, and {last}'**
  String listEnd(String first, String last);

  /// What a screen reader says for the small (i) button in the corner of the map while the map's credits (OpenStreetMap and the other data sources) are hidden; tapping it shows them.
  ///
  /// In en, this message translates to:
  /// **'Show map credits'**
  String get mapCreditsShow;

  /// What a screen reader says for the small (i) button in the corner of the map while the map's credits are shown; tapping it hides them.
  ///
  /// In en, this message translates to:
  /// **'Hide map credits'**
  String get mapCreditsHide;

  /// A credit among the map's credits in the corner of the map, after OpenStreetMap's and the others, linking to ODOT's entry in Cardinal's terms of use: live traffic comes from the Oregon Department of Transportation, whose terms require crediting it. Keep "ODOT", the agency's own abbreviation, as it is.
  ///
  /// In en, this message translates to:
  /// **'Traffic data courtesy of ODOT'**
  String get mapCreditsTraffic;

  /// Title of a confirmation before calculating directions for a long trip.
  ///
  /// In en, this message translates to:
  /// **'Get long-distance directions?'**
  String get longTripTitle;

  /// Explains why we ask before routing a long trip. Keep short for car screens.
  ///
  /// In en, this message translates to:
  /// **'Trips this long take a lot of computing power to plan.'**
  String get longTripMessage;

  /// The limit is a distance with units, such as 300 km.
  ///
  /// In en, this message translates to:
  /// **'Beyond {limit}, only driving and transit directions are available.'**
  String longTripModes(String limit);

  /// Calculate long-distance directions.
  ///
  /// In en, this message translates to:
  /// **'Continue'**
  String get longTripContinue;

  /// Return to the place without calculating directions.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get longTripCancel;

  /// On a car's screen (Android Auto), with no trip under way: the title of the panel beside the map whose first row opens your saved places, followed by your recent searches; choosing any place gets directions there.
  ///
  /// In en, this message translates to:
  /// **'Destinations'**
  String get carDestinations;

  /// On a car's screen (Android Auto), the first row of the Destinations panel, which opens the list of your saved places, and that list's title.
  ///
  /// In en, this message translates to:
  /// **'Saved places'**
  String get carSavedPlaces;

  /// When a car navigation request includes an unsupported mode, stop, or avoidance.
  ///
  /// In en, this message translates to:
  /// **'Can\'t use those directions. Ask for a single driving destination.'**
  String get carUnsupportedDirections;

  /// The car could not resolve a requested destination.
  ///
  /// In en, this message translates to:
  /// **'Couldn\'t find that place'**
  String get carDestinationNotFound;

  /// Title when selecting a new destination during an active trip.
  ///
  /// In en, this message translates to:
  /// **'Replace destination?'**
  String get carReplaceDestination;

  /// On the car when Cardinal doesn't have permission to get location.
  ///
  /// In en, this message translates to:
  /// **'When safely parked, allow precise location for Cardinal on your phone.'**
  String get carAllowLocation;

  /// On the car when the phone's location services are disabled.
  ///
  /// In en, this message translates to:
  /// **'When safely parked, turn on location on your phone.'**
  String get carEnableLocation;

  /// Brief feedback once a navigation request is received.
  ///
  /// In en, this message translates to:
  /// **'Finding a route…'**
  String get carFindingRoute;

  /// On a car's screen (Android Auto), where the next maneuver goes, after you chose a place from Destinations and directions there couldn't be found, for a reason other than there being no route or no offline area.
  ///
  /// In en, this message translates to:
  /// **'Couldn\'t find a route'**
  String get carDirectionsFailed;
}

class _AppLocalizationsDelegate
    extends LocalizationsDelegate<AppLocalizations> {
  const _AppLocalizationsDelegate();

  @override
  Future<AppLocalizations> load(Locale locale) {
    return SynchronousFuture<AppLocalizations>(lookupAppLocalizations(locale));
  }

  @override
  bool isSupported(Locale locale) =>
      <String>['en'].contains(locale.languageCode);

  @override
  bool shouldReload(_AppLocalizationsDelegate old) => false;
}

AppLocalizations lookupAppLocalizations(Locale locale) {
  // Lookup logic when only language code is specified.
  switch (locale.languageCode) {
    case 'en':
      return AppLocalizationsEn();
  }

  throw FlutterError(
    'AppLocalizations.delegate failed to load unsupported locale "$locale". This is likely '
    'an issue with the localizations generation tool. Please file an issue '
    'on GitHub with a reproducible sample app and the gen-l10n configuration '
    'that was used.',
  );
}
