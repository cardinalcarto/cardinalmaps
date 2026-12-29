import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import '../ui/theme.dart' show emojiFontFallback;
import 'common.dart';
import 'controller.dart';
import 'forms.dart';
import 'model.dart';
import 'profile.dart';

/// Color is decorative. Only the chosen emoji is shared.
class MapAvatar extends StatelessWidget {
  const MapAvatar(
    this.emoji, {
    super.key,
    this.size = 44,
    this.blocked = false,
  });

  final String emoji;
  final double size;
  final bool blocked;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final palette = Theme.of(context).brightness == Brightness.dark
        ? const [
            Color(0xff274f4a),
            Color(0xff533952),
            Color(0xff53452d),
            Color(0xff353f63),
          ]
        : const [
            Color(0xffc8f2e5),
            Color(0xffffdfed),
            Color(0xffffeabd),
            Color(0xffe1e6ff),
          ];
    final label = avatars[emoji];
    return CircleAvatar(
      radius: size / 2,
      backgroundColor: blocked || label == null
          ? colors.surfaceContainerHighest
          : palette[emoji.hashCode % palette.length],
      child: blocked || label == null
          ? Icon(
              blocked ? Icons.block : Icons.person_outline,
              size: size * .5,
              color: colors.onSurfaceVariant,
            )
          : Text(
              emoji,
              semanticsLabel: label,
              textScaler: TextScaler.noScaling,
              style: TextStyle(
                fontSize: size * .56,
                height: 1.1,
                fontFamilyFallback: emojiFontFallback,
              ),
            ),
    );
  }
}

/// The two sides of a request display the same submitted profile and code.
/// Keep the code separate from the user-provided name, even in RTL text.
class RequestIdentity extends StatelessWidget {
  const RequestIdentity(this.profile, this.request, {super.key, this.onReview});

  final MapProfile profile;
  final String request;
  final VoidCallback? onReview;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final code = requestCode(request);
    final style = theme.textTheme.titleMedium?.copyWith(
      color: theme.colorScheme.primary,
      letterSpacing: 1.3,
    );
    return ListTile(
      contentPadding: onReview == null ? EdgeInsets.zero : null,
      leading: MapAvatar(profile.emoji),
      title: Text(
        profile.name.isEmpty ? 'Name unavailable' : profile.name,
        maxLines: onReview == null ? null : 2,
        overflow: onReview == null ? null : TextOverflow.ellipsis,
        style: theme.textTheme.titleMedium?.copyWith(
          fontWeight: FontWeight.bold,
        ),
      ),
      subtitle: Directionality(
        textDirection: TextDirection.ltr,
        child: onReview == null
            ? SelectableText(code, style: style)
            : Text(code, style: style),
      ),
      onTap: onReview,
      trailing: onReview == null
          ? null
          : TextButton(onPressed: onReview, child: const Text('Review')),
    );
  }
}

String memberByline(MapMember? author, String? me) {
  if (author == null) return 'Former member';
  return author.author == me ? '${author.label} (you)' : author.label;
}

class MemberAvatars extends StatelessWidget {
  const MemberAvatars(this.map, {super.key, this.limit = 3});

  final SharedMap map;
  final int limit;

  @override
  Widget build(BuildContext context) {
    final people = map.members
        .where((member) => !member.blocked)
        .take(limit)
        .toList();
    if (people.isEmpty) return const Icon(Icons.group_outlined);
    return ExcludeSemantics(
      child: SizedBox(
        width: 36 + 21.0 * (people.length - 1),
        height: 36,
        child: Stack(
          children: [
            for (final (index, person) in people.indexed)
              PositionedDirectional(
                start: 21.0 * index,
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: Theme.of(context).colorScheme.surface,
                  ),
                  child: Padding(
                    padding: const EdgeInsets.all(2),
                    child: MapAvatar(person.profile.emoji, size: 32),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

Future<void> editProfile(BuildContext context) async {
  final maps = SharedMapsScope.maybeRead(context)!;
  await maps.start();
  if (!context.mounted ||
      maps.readFailed ||
      ModalRoute.isCurrentOf(context) == false) {
    return;
  }
  await openScreen<void>(context, _EditProfilePage(initial: maps.profile));
}

class ProfileTile extends StatelessWidget {
  const ProfileTile({super.key, this.joining = false});
  final bool joining;

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    final profile = maps.profile;
    final theme = Theme.of(context);
    if (!joining) {
      return Tooltip(
        message: 'Edit profile',
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxWidth: MediaQuery.textScalerOf(context).scale(14) > 18
                ? 164
                : 108,
          ),
          child: TextButton(
            style: TextButton.styleFrom(
              padding: const EdgeInsets.symmetric(horizontal: 6),
              backgroundColor: theme.colorScheme.secondaryContainer.withValues(
                alpha: .55,
              ),
            ),
            onPressed: () => editProfile(context),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                MapAvatar(profile.emoji, size: 32),
                const SizedBox(width: 6),
                Flexible(
                  child: Text(
                    profile.name,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
          ),
        ),
      );
    }
    return Card.filled(
      color: theme.colorScheme.secondaryContainer.withValues(alpha: .55),
      margin: EdgeInsets.zero,
      clipBehavior: Clip.antiAlias,
      child: ListTile(
        contentPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        leading: MapAvatar(profile.emoji, size: 52),
        title: Text(
          profile.name,
          maxLines: 2,
          overflow: TextOverflow.ellipsis,
          style: theme.textTheme.titleMedium?.copyWith(
            fontWeight: FontWeight.bold,
          ),
        ),
        subtitle: const Text('How others will see you'),
        trailing: IconButton(
          tooltip: 'Edit profile',
          icon: const Icon(Icons.edit_outlined),
          onPressed: () => editProfile(context),
        ),
        onTap: () => editProfile(context),
      ),
    );
  }
}

class _EditProfilePage extends StatefulWidget {
  const _EditProfilePage({required this.initial});
  final MapProfile initial;

  @override
  State<_EditProfilePage> createState() => _EditProfilePageState();
}

class _EditProfilePageState extends State<_EditProfilePage> {
  final _form = GlobalKey<FormState>();
  late final _name = TextEditingController(text: widget.initial.name);
  late String _emoji = widget.initial.emoji.isEmpty
      ? '🦉'
      : widget.initial.emoji;
  bool _saving = false;

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  void _shuffle() {
    final next = MapProfile.generate();
    setState(() {
      _name.text = next.name;
      _emoji = next.emoji;
    });
  }

  Future<void> _save() async {
    if (!_form.currentState!.validate()) return;
    final maps = SharedMapsScope.maybeRead(context)!;
    setState(() => _saving = true);
    try {
      if (!await agreeToMapRules(context)) {
        if (mounted) setState(() => _saving = false);
        return;
      }
      await maps.updateProfile(MapProfile(_name.text.trim(), _emoji));
      if (mounted) finishSharedSheet(context);
    } on Object {
      if (mounted) {
        setState(() => _saving = false);
        message(context, 'Couldn’t save your profile. Try again.');
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return SharedSheet(
      title: 'Edit profile',
      actions: [
        TextButton(
          onPressed: _saving ? null : _save,
          child: const Text('Save'),
        ),
      ],
      preview: Padding(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 8),
        child: Column(
          children: [
            MapAvatar(_emoji, size: 88),
            const SizedBox(height: 16),
            Form(
              key: _form,
              child: TextFormField(
                enabled: !_saving,
                controller: _name,
                onTap: () => expandForEditing(context),
                textCapitalization: TextCapitalization.words,
                enableIMEPersonalizedLearning: false,
                decoration: const InputDecoration(
                  labelText: 'Display name',
                  border: OutlineInputBorder(),
                ),
                validator: (value) => Entry(
                  'Display name',
                  limit: 512 - utf8.encode('$_emoji ').length,
                ).validate(value),
              ),
            ),
            const SizedBox(height: 8),
            TextButton.icon(
              icon: const Icon(Icons.shuffle_rounded),
              onPressed: _saving ? null : _shuffle,
              label: const Text('Try another name and emoji'),
            ),
            const SizedBox(height: 8),
            const Text(
              'Everyone on your shared maps will see this name and emoji. Changes apply to all your maps.',
              textAlign: TextAlign.center,
            ),
            const SizedBox(height: 24),
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: Text(
                'Choose your avatar',
                style: theme.textTheme.titleMedium,
              ),
            ),
          ],
        ),
      ),
      slivers: [
        SliverPadding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 24),
          sliver: SliverGrid.builder(
            gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(
              maxCrossAxisExtent: 62,
              mainAxisExtent: 56,
            ),
            itemCount: avatars.length,
            itemBuilder: (context, i) {
              final avatar = avatars.entries.elementAt(i);
              final selected = avatar.key == _emoji;
              return Semantics(
                label: avatar.value,
                selected: selected,
                button: true,
                child: Ink(
                  decoration: selected
                      ? BoxDecoration(
                          color: colors.primaryContainer,
                          borderRadius: BorderRadius.circular(16),
                          border: Border.all(color: colors.primary, width: 2),
                        )
                      : null,
                  child: InkWell(
                    borderRadius: BorderRadius.circular(16),
                    onTap: _saving
                        ? null
                        : () => setState(() => _emoji = avatar.key),
                    child: Center(
                      child: ExcludeSemantics(
                        child: Text(
                          avatar.key,
                          textScaler: TextScaler.noScaling,
                          style: const TextStyle(
                            fontSize: 27,
                            fontFamilyFallback: emojiFontFallback,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              );
            },
          ),
        ),
      ],
    );
  }
}
