import 'dart:math' as math;
import 'dart:ui';

/// Keeps the texture at the source aspect ratio and at most as large as the
/// fitted picture. A cover fit needs the cropped pixels as well.
Size? fittedTextureSize(Size source, Size viewport, {required bool fill}) {
  if (source.isEmpty || viewport.isEmpty || !viewport.isFinite) return null;
  final widthScale = viewport.width / source.width;
  final heightScale = viewport.height / source.height;
  final scale = (fill ? math.max : math.min)(widthScale, heightScale);
  if (scale >= 1) return null;
  return Size(
    math.max(1, (source.width * scale).ceil()).toDouble(),
    math.max(1, (source.height * scale).ceil()).toDouble(),
  );
}
