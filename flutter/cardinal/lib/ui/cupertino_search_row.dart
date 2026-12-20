import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoButton;
import 'package:material_ui/material_ui.dart';

/// An iOS search field with Cancel beside it while searching.
class CupertinoSearchRow extends StatelessWidget {
  const CupertinoSearchRow({
    super.key,
    required this.field,
    required this.onCancel,
    this.endPadding = 0,
  });

  final Widget field;
  final VoidCallback? onCancel;
  final double endPadding;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, constraints) => Row(
      children: [
        Expanded(child: field),
        AnimatedSize(
          duration: const Duration(milliseconds: 200),
          curve: Curves.easeOut,
          child: onCancel == null
              ? SizedBox(width: endPadding)
              // Reserve room for the query and the clear icon, both of which
              // grow with Dynamic Type. Only shrink Cancel if it won't fit.
              : ConstrainedBox(
                  constraints: BoxConstraints(
                    maxWidth: constraints.maxWidth * 0.4,
                  ),
                  child: CupertinoButton(
                    padding: EdgeInsetsDirectional.only(
                      start: 12,
                      end: endPadding,
                    ),
                    onPressed: onCancel,
                    child: const FittedBox(
                      fit: BoxFit.scaleDown,
                      child: Text('Cancel'),
                    ),
                  ),
                ),
        ),
      ],
    ),
  );
}
