import 'package:material_ui/material_ui.dart';
import 'package:share_plus/share_plus.dart';

import 'common.dart';
import 'controller.dart';
import 'link.dart';

class ShareMapButton extends StatefulWidget {
  const ShareMapButton(this.id, {super.key, this.compact = false});
  final String id;
  final bool compact;

  @override
  State<ShareMapButton> createState() => _ShareMapButtonState();
}

class _ShareMapButtonState extends State<ShareMapButton> {
  bool _busy = false;

  Future<void> _share() async {
    if (_busy) return;
    final id = widget.id;
    final maps = SharedMapsScope.maybeRead(context)!;
    setState(() => _busy = true);
    try {
      if (!await agreeToMapRules(context) || !mounted || widget.id != id) {
        return;
      }
      final link = await maps.invitation(id);
      if (!mounted ||
          widget.id != id ||
          ModalRoute.of(context)?.isCurrent == false) {
        return;
      }
      final map = maps.find(id);
      if (map == null || !map.canManage) return;
      if (link == null) {
        message(context, 'Tap Share again once the map has synced.');
        return;
      }
      // Even when sharing from a nested list, the invitation covers the map.
      final title = map.title?.text ?? 'Shared map';
      final box = context.findRenderObject() as RenderBox;
      await SharePlus.instance.share(
        ShareParams(
          title: title,
          subject: title,
          text: SharedMapLink.shareText(title, link),
          sharePositionOrigin: box.localToGlobal(Offset.zero) & box.size,
        ),
      );
    } on Object {
      if (mounted) message(context, 'Couldn’t share this map. Try again.');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final icon = _busy
        ? const SizedBox.square(
            dimension: 18,
            child: CircularProgressIndicator(strokeWidth: 2),
          )
        : const Icon(Icons.share_outlined);
    if (widget.compact || MediaQuery.textScalerOf(context).scale(14) > 18) {
      return IconButton(
        tooltip: 'Share map',
        icon: icon,
        onPressed: _busy ? null : _share,
      );
    }
    return Tooltip(
      message: 'Share map',
      child: FilledButton.tonalIcon(
        onPressed: _busy ? null : _share,
        icon: icon,
        label: const Text('Share'),
      ),
    );
  }
}
