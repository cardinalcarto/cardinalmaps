import 'package:geolocator/geolocator.dart' show LocationPermission;
import 'package:material_ui/material_ui.dart';

import '../config.dart' show simulateNavigation;
import '../map/location.dart';
import '../saved/saved_feedback.dart';
import '../ui/adaptive.dart';
import '../ui/app_visibility.dart';
import 'route_source.dart';

/// Android's approximate grant is enough for a preview. Neither turn-by-turn
/// nor Go can follow the trip with fixes hundreds of meters off. Check at Start,
/// before taking a wake lock, starting a service or replacing another trip.
Future<bool> readyForGuidance(BuildContext context) async {
  if (simulateNavigation ||
      Theme.of(context).platform != TargetPlatform.android) {
    return true;
  }
  final source = DirectionsScope.of(context).location;
  final page = ModalRoute.of(context);
  bool current() => appVisible && page?.isCurrent != false;
  try {
    if (!await source.serviceEnabled()) {
      if (context.mounted && current()) {
        showSheetMessage(
          context,
          'Location is off',
          action: 'Settings',
          onAction: source.openLocationSettings,
        );
      }
      return false;
    }
    final permission = await permissionToLocate(
      source,
      explain: () async =>
          context.mounted &&
          current() &&
          await showLocationDisclosure(context) == true,
    );
    if (locationAllowed(permission)) {
      if (await source.hasPrecisePermission()) return current();
    } else if (permission != LocationPermission.deniedForever) {
      return false;
    }
    if (!context.mounted || !current()) return false;
    final settings = await showAppDialog<bool>(
      context: context,
      title: 'Precise location needed',
      scrollable: true,
      message:
          'To guide you along a route and tell when you reach a turn or stop, '
          'Cardinal needs precise location. You can still browse the map and plan trips without it.',
      actions: const [
        AppDialogAction(label: 'Cancel', value: false),
        AppDialogAction(label: 'Settings', value: true, isDefault: true),
      ],
    );
    if (settings == true) await source.openAppSettings();
  } on Object {
    if (context.mounted && current()) {
      showSheetMessage(context, "Your location isn't available right now");
    }
  }
  return false;
}
