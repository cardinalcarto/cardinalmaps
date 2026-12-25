/// The offline mode switch, and live transit's under it, as rows: on the Offline tab
/// and on the Settings page.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../ui/adaptive.dart';
import 'offline_mode.dart';

/// Offline mode's row: its name, what it does, and its switch. Tapping the row flips
/// it too. The switch is disabled, at off, until the setting has been read, which is
/// long before anyone can open the page it's on.
class OfflineModeTile extends StatelessWidget {
  const OfflineModeTile({super.key, this.leading});

  final Widget? leading;

  @override
  Widget build(BuildContext context) {
    final mode = OfflineModeScope.maybeOf(context);
    final value = mode?.value;
    final change = mode == null || value == null
        ? null
        : (bool on) => unawaited(mode.set(on));
    return AppSwitchTile(
      leading: leading,
      title: 'Offline mode',
      description: "Use only what's downloaded",
      value: value ?? false,
      onChanged: change,
    );
  }
}

/// Live transit's row, under offline mode's: whether real-time transit is still fetched
/// in offline mode, while trips are planned on the device. Disabled while offline mode
/// is off, when the hosted router applies real-time itself, and until both settings
/// have been read; it keeps its value either way.
class LiveTransitTile extends StatelessWidget {
  const LiveTransitTile({super.key, this.leading});

  final Widget? leading;

  @override
  Widget build(BuildContext context) {
    final mode = OfflineModeScope.maybeOf(context);
    if (mode == null) return _row(null, null);
    return ValueListenableBuilder<bool?>(
      valueListenable: mode.liveTransit,
      builder: (context, value, _) => _row(
        value,
        value == null || mode.value != true
            ? null
            : (bool on) => unawaited(mode.setLiveTransit(on)),
      ),
    );
  }

  Widget _row(bool? value, ValueChanged<bool>? change) => AppSwitchTile(
    leading: leading,
    title: 'Live transit in offline mode',
    description: 'Get arrivals online. Trips stay on this device.',
    value: value ?? false,
    onChanged: change,
  );
}
