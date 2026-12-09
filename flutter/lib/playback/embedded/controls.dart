import 'package:brentv/theme.dart';
import 'package:flutter/material.dart';
import 'package:media_kit/media_kit.dart' as mk;

/// Bars and messages over the video use dwl's #222222, slightly see-through
/// so the picture stays visible behind them.
Color playerBarColor(BuildContext context) =>
    Theme.of(context).colorScheme.surface.withValues(alpha: 0.9);

String formatDuration(Duration d) {
  final h = d.inHours;
  final m = d.inMinutes.remainder(60).toString().padLeft(2, '0');
  final s = d.inSeconds.remainder(60).toString().padLeft(2, '0');
  return h > 0 ? '$h:$m:$s' : '$m:$s';
}

/// A short message in the top-left corner, like mpv's OSD.
class PlayerMessage extends StatelessWidget {
  final String text;
  const PlayerMessage(this.text, {super.key});

  @override
  Widget build(BuildContext context) => Container(
    constraints: const BoxConstraints(maxWidth: 560),
    padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
    decoration: BoxDecoration(
      color: playerBarColor(context),
      borderRadius: cornerRadius(context, 8),
    ),
    child: Text(text, style: Theme.of(context).textTheme.bodyLarge),
  );
}

class PlayerTopBar extends StatelessWidget {
  final String title;
  final String? detail;
  final Widget? trailing;
  final VoidCallback onBack;
  final VoidCallback onMenu;
  final bool menuOpen;
  const PlayerTopBar({
    super.key,
    required this.title,
    this.detail,
    this.trailing,
    required this.onBack,
    required this.onMenu,
    required this.menuOpen,
  });

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    return Material(
      color: playerBarColor(context),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
        child: Row(
          children: [
            IconButton(
              tooltip: 'Close player (Q)',
              onPressed: onBack,
              icon: const Icon(Icons.arrow_back),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: text.titleMedium?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (detail != null && detail!.isNotEmpty)
                    Text(
                      detail!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: text.labelMedium?.copyWith(
                        color: Theme.of(context).colorScheme.onSurfaceVariant,
                      ),
                    ),
                ],
              ),
            ),
            ?trailing,
            const SizedBox(width: 8),
            IconButton(
              tooltip: menuOpen ? 'Hide menu (Tab)' : 'Menu (Tab)',
              onPressed: onMenu,
              icon: Icon(menuOpen ? Icons.menu_open : Icons.menu),
            ),
          ],
        ),
      ),
    );
  }
}

class PlayerBottomBar extends StatelessWidget {
  final mk.Player player;
  final bool live;
  final bool canSwitch;
  final bool fullscreen;
  final bool fill;
  final VoidCallback onPrevious;
  final VoidCallback onNext;
  final VoidCallback onFullscreen;
  final VoidCallback onFill;
  final VoidCallback onMute;
  final Widget? record;
  const PlayerBottomBar({
    super.key,
    required this.player,
    required this.live,
    required this.canSwitch,
    required this.fullscreen,
    required this.fill,
    required this.onPrevious,
    required this.onNext,
    required this.onFullscreen,
    required this.onFill,
    required this.onMute,
    this.record,
  });

  @override
  Widget build(BuildContext context) {
    final progress = live ? const _LiveLabel() : PlayerSeekBar(player: player);
    final transport = [
      if (canSwitch)
        IconButton(
          tooltip: live ? 'Previous channel (PgDn)' : 'Previous (PgDn)',
          onPressed: onPrevious,
          icon: const Icon(Icons.skip_previous),
        ),
      StreamBuilder<bool>(
        stream: player.stream.playing,
        initialData: player.state.playing,
        builder: (context, playing) => IconButton(
          tooltip: playing.data == true ? 'Pause (Space)' : 'Play (Space)',
          onPressed: player.playOrPause,
          icon: Icon(playing.data == true ? Icons.pause : Icons.play_arrow),
        ),
      ),
      if (canSwitch)
        IconButton(
          tooltip: live ? 'Next channel (PgUp)' : 'Next (PgUp)',
          onPressed: onNext,
          icon: const Icon(Icons.skip_next),
        ),
    ];
    final controls = [
      ?record,
      PlayerVolume(player: player, onMute: onMute),
      IconButton(
        tooltip: fill ? 'Fit picture (Z)' : 'Fill window (Z)',
        onPressed: onFill,
        icon: Icon(fill ? Icons.fit_screen : Icons.aspect_ratio),
      ),
      IconButton(
        tooltip: fullscreen ? 'Leave fullscreen (F)' : 'Fullscreen (F)',
        onPressed: onFullscreen,
        icon: Icon(fullscreen ? Icons.fullscreen_exit : Icons.fullscreen),
      ),
    ];
    return Material(
      color: playerBarColor(context),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
        child: LayoutBuilder(
          builder: (context, constraints) => constraints.maxWidth < 540
              ? Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    progress,
                    Wrap(
                      alignment: WrapAlignment.center,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [...transport, ...controls],
                    ),
                  ],
                )
              : Row(
                  children: [
                    ...transport,
                    const SizedBox(width: 8),
                    Expanded(child: progress),
                    const SizedBox(width: 8),
                    ...controls,
                  ],
                ),
        ),
      ),
    );
  }
}

class _LiveLabel extends StatelessWidget {
  const _LiveLabel();
  @override
  Widget build(BuildContext context) => Align(
    alignment: Alignment.centerLeft,
    child: Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
      decoration: BoxDecoration(
        color: Theme.of(context).colorScheme.primary,
        borderRadius: cornerRadius(context, 4),
      ),
      child: const Text('LIVE'),
    ),
  );
}

class PlayerSeekBar extends StatefulWidget {
  final mk.Player player;
  const PlayerSeekBar({super.key, required this.player});
  @override
  State<PlayerSeekBar> createState() => _PlayerSeekBarState();
}

class _PlayerSeekBarState extends State<PlayerSeekBar> {
  double? _dragging;

  @override
  Widget build(BuildContext context) {
    final player = widget.player;
    return StreamBuilder<Duration>(
      stream: player.stream.duration,
      initialData: player.state.duration,
      builder: (context, durationSnapshot) => StreamBuilder<Duration>(
        stream: player.stream.position,
        initialData: player.state.position,
        builder: (context, positionSnapshot) {
          final duration = durationSnapshot.data ?? Duration.zero;
          final position = positionSnapshot.data ?? Duration.zero;
          final max = duration.inMilliseconds.toDouble();
          final value = (_dragging ?? position.inMilliseconds)
              .clamp(0, max)
              .toDouble();
          return Row(
            children: [
              Text(
                formatDuration(Duration(milliseconds: value.round())),
                style: const TextStyle(
                  fontFeatures: [FontFeature.tabularFigures()],
                ),
              ),
              Expanded(
                child: Slider(
                  value: max <= 0 ? 0 : value,
                  max: max <= 0 ? 1 : max,
                  onChanged: max <= 0
                      ? null
                      : (v) => setState(() => _dragging = v),
                  onChangeEnd: max <= 0
                      ? null
                      : (v) {
                          player.seek(Duration(milliseconds: v.round()));
                          setState(() => _dragging = null);
                        },
                ),
              ),
              Text(
                formatDuration(duration),
                style: const TextStyle(
                  fontFeatures: [FontFeature.tabularFigures()],
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

class PlayerVolume extends StatelessWidget {
  final mk.Player player;
  final VoidCallback onMute;
  const PlayerVolume({super.key, required this.player, required this.onMute});

  @override
  Widget build(BuildContext context) => StreamBuilder<double>(
    stream: player.stream.volume,
    initialData: player.state.volume,
    builder: (context, snapshot) {
      final volume = snapshot.data ?? 100;
      return Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          IconButton(
            tooltip: volume == 0 ? 'Unmute (M)' : 'Mute (M)',
            onPressed: onMute,
            icon: Icon(
              volume == 0
                  ? Icons.volume_off
                  : volume < 50
                  ? Icons.volume_down
                  : Icons.volume_up,
            ),
          ),
          SizedBox(
            width: 110,
            child: Slider(
              value: volume.clamp(0, 100),
              max: 100,
              onChanged: player.setVolume,
            ),
          ),
        ],
      );
    },
  );
}
