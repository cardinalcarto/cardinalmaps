import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import 'sheet.dart';

class Entry {
  const Entry(
    this.label, {
    this.initial = '',
    this.optional = false,
    this.lines = 1,
    this.limit = 512,
    this.secret = false,
  });
  final String label;
  final String initial;
  final bool optional;
  final int lines;
  final int limit;
  final bool secret;

  /// Give a note its own scrollable field. Changing the text or moving the
  /// caret must not change how much of the map is covered.
  TextFormField field(
    BuildContext context, {
    required ValueChanged<String> onSaved,
    VoidCallback? onTap,
    bool readOnly = false,
    bool reserveError = false,
    TextInputAction? action,
  }) => TextFormField(
    initialValue: initial,
    readOnly: readOnly,
    onTap: onTap,
    decoration: InputDecoration(
      labelText: label,
      alignLabelWithHint: lines > 1,
      helperText: reserveError ? ' ' : null,
      border: const OutlineInputBorder(),
    ),
    autocorrect: !secret,
    enableSuggestions: !secret,
    textCapitalization: secret
        ? TextCapitalization.none
        : lines == 1
        ? TextCapitalization.words
        : TextCapitalization.sentences,
    textInputAction: action,
    enableIMEPersonalizedLearning: false,
    obscureText: secret,
    keyboardType: lines == 1 ? TextInputType.text : TextInputType.multiline,
    // The map stays full-screen behind the keyboard. The sheet can scroll
    // into that space, so include the inset when revealing the caret.
    scrollPadding: EdgeInsets.fromLTRB(
      20,
      20,
      20,
      MediaQuery.viewInsetsOf(context).bottom + 20,
    ),
    minLines: lines,
    maxLines: lines,
    validator: validate,
    onSaved: (s) => onSaved(s!.trim()),
  );

  String? validate(String? raw) {
    final text = (raw ?? '').trim();
    if (text.isEmpty && !optional) return 'Required';
    if (utf8.encode(text).length > limit) return 'Please shorten this text';
    final check = lines == 1 ? text : text.replaceAll('\n', '');
    if (RegExp(
      r'[\p{Cc}\p{Zl}\p{Zp}\p{Bidi_Control}]',
      unicode: true,
    ).hasMatch(check)) {
      return 'Remove control characters';
    }
    return null;
  }
}

/// Invite links are secrets. Ordinary map text can use keyboard suggestions
/// without opting into personalized learning.
Future<List<String>?> editFields(
  BuildContext context, {
  required String title,
  required String accept,
  required List<Entry> fields,
  String? detail,
}) {
  final form = GlobalKey<FormState>();
  final values = List.filled(fields.length, '');
  return openScreen<List<String>>(
    context,
    Builder(
      builder: (context) => SharedSheet(
        title: title,
        leading: TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
        actions: [
          FilledButton(
            onPressed: () {
              if (form.currentState!.validate()) {
                form.currentState!.save();
                Navigator.pop(context, values);
              }
            },
            child: Text(accept),
          ),
        ],
        preview: Padding(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
          child: Form(
            key: form,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (detail != null) Text(detail),
                for (final (i, f) in fields.indexed)
                  Padding(
                    padding: const EdgeInsets.only(top: 14),
                    child: f.field(
                      context,
                      onTap: () => expandForEditing(context),
                      action: i < fields.length - 1
                          ? TextInputAction.next
                          : null,
                      onSaved: (s) => values[i] = s,
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    ),
  );
}
