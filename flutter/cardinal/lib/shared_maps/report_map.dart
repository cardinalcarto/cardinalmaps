import 'package:material_ui/material_ui.dart';

import 'common.dart';
import 'controller.dart';
import 'forms.dart';

/// Always report the map as a whole. No place, note, list path, member or
/// operation is passed from the menu that opened the form.
Future<void> reportMap(BuildContext context, String map) async {
  final sent = await openScreen<bool>(context, _ReportMapPage(map));
  if (sent == true && context.mounted) {
    message(context, 'Report queued for delivery.');
  }
}

class _ReportMapPage extends StatefulWidget {
  const _ReportMapPage(this.map);
  final String map;

  @override
  State<_ReportMapPage> createState() => _ReportMapPageState();
}

class _ReportMapPageState extends State<_ReportMapPage> {
  static const _details = Entry(
    'What happened? (optional)',
    optional: true,
    lines: 3,
    limit: 4096,
  );

  final _form = GlobalKey<FormState>();
  final _text = TextEditingController();
  String? _reason;
  bool _sending = false;

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    if (_sending || _reason == null || !_form.currentState!.validate()) return;
    setState(() => _sending = true);
    final details = _text.text.trim();
    final saved = await perform(context, widget.map, {
      'action': 'report_map',
      'reason': _reason,
      if (details.isNotEmpty) 'details': details,
    });
    if (!mounted) return;
    if (saved != null) {
      finishSharedSheet(context, true);
    } else {
      setState(() => _sending = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final map = SharedMapsScope.of(context).find(widget.map);
    final theme = Theme.of(context);
    return SharedSheet(
      title: 'Report map',
      slivers: [
        if (map == null || !map.joined)
          const SharedSheetMessage('This map is no longer available.')
        else
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(20, 8, 20, 24),
            sliver: SliverToBoxAdapter(
              child: Form(
                key: _form,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Text(
                      map.title?.text ?? 'Shared map',
                      style: theme.textTheme.titleLarge,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                    ),
                    const SizedBox(height: 16),
                    Text(
                      'Why are you reporting this map?',
                      style: theme.textTheme.titleMedium,
                    ),
                    RadioGroup<String>(
                      groupValue: _reason,
                      onChanged: (value) {
                        if (!_sending) setState(() => _reason = value);
                      },
                      child: Column(
                        children: [
                          for (final (code, label) in reportReasons)
                            RadioListTile<String>(
                              contentPadding: EdgeInsets.zero,
                              title: Text(label),
                              value: code,
                            ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 12),
                    ExcludeSemantics(child: Text(_details.label)),
                    const SizedBox(height: 8),
                    Semantics(
                      label: _details.label,
                      child: TextFormField(
                        controller: _text,
                        onTap: () => expandForEditing(context),
                        readOnly: _sending,
                        decoration: const InputDecoration(
                          border: OutlineInputBorder(),
                        ),
                        textCapitalization: TextCapitalization.sentences,
                        keyboardType: TextInputType.multiline,
                        enableIMEPersonalizedLearning: false,
                        minLines: _details.lines,
                        maxLines: null,
                        scrollPhysics: const NeverScrollableScrollPhysics(),
                        validator: _details.validate,
                      ),
                    ),
                    const SizedBox(height: 12),
                    Text(
                      'Cardinal moderators can read your reason and anything you write here. Leave out private details and invitation links.',
                      style: theme.textTheme.bodyMedium,
                    ),
                    const SizedBox(height: 6),
                    Text(
                      'The report includes identifiers for this map and your installation. No names, places, notes or keys are attached.',
                      style: theme.textTheme.bodySmall,
                    ),
                    const SizedBox(height: 18),
                    FilledButton(
                      onPressed: _sending || _reason == null ? null : _send,
                      child: const Text('Send report'),
                    ),
                    TextButton(
                      onPressed: _sending ? null : () => Navigator.pop(context),
                      child: const Text('Cancel'),
                    ),
                  ],
                ),
              ),
            ),
          ),
      ],
    );
  }
}
