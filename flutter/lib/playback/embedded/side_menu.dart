import 'dart:async';

import 'package:brentv/models/channel.dart';
import 'package:brentv/models/media_type.dart';
import 'package:brentv/playback/feeds.dart';
import 'package:brentv/theme.dart';
import 'package:flutter/material.dart';

const playerMenuWidth = 360.0;

/// A choice in the Tracks tab: an audio or subtitle track.
class TrackChoice {
  final String id;
  final String label;
  const TrackChoice(this.id, this.label);
}

/// The player's side menu: what is playing, input rate, buffering and feeds,
/// channels, audio and subtitle tracks, and stream details.
class PlayerMenu extends StatelessWidget {
  final Channel channel;
  final Channel? listed;
  final String programmes;

  /// Null until the alternate feeds are known.
  final List<Feed>? feeds;
  final Feed feed;
  final Future<List<(String, String)>> Function() loadStreamInfo;
  final int cacheSecs;
  final int demuxerMaxMb;
  final ValueChanged<int> onCacheSecs;
  final ValueChanged<int> onDemuxerMaxMb;
  final ValueChanged<Feed> onFeed;

  final List<Channel> channels;
  final Future<List<Channel>> Function() loadFavorites;
  final void Function(Channel channel, List<Channel> list) onChannel;
  final VoidCallback onPrevious;
  final VoidCallback onNext;
  final VoidCallback? onLast;

  final List<TrackChoice> audio;
  final String audioSelected;
  final ValueChanged<String> onAudio;
  final List<TrackChoice> subtitles;
  final String subtitleSelected;
  final ValueChanged<String> onSubtitle;

  final Future<List<(String, String)>> Function() loadInfo;
  final Widget? record;
  final VoidCallback onClose;
  final TabController? controller;

  const PlayerMenu({
    super.key,
    required this.channel,
    required this.listed,
    required this.programmes,
    required this.feeds,
    required this.feed,
    required this.loadStreamInfo,
    required this.cacheSecs,
    required this.demuxerMaxMb,
    required this.onCacheSecs,
    required this.onDemuxerMaxMb,
    required this.onFeed,
    required this.channels,
    required this.loadFavorites,
    required this.onChannel,
    required this.onPrevious,
    required this.onNext,
    required this.onLast,
    required this.audio,
    required this.audioSelected,
    required this.onAudio,
    required this.subtitles,
    required this.subtitleSelected,
    required this.onSubtitle,
    required this.loadInfo,
    required this.onClose,
    this.record,
    this.controller,
  });

  static const tabs = ['Stream', 'Channels', 'Tracks', 'Info'];

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final text = Theme.of(context).textTheme;
    final live = channel.mediaType == MediaType.livestream;
    return Material(
      color: scheme.surface,
      shape: Border(
        left: BorderSide(color: scheme.outline, width: borderWidth),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: borderWidth),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 8, 4),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          channel.name,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: text.titleMedium?.copyWith(
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        if (programmes.isNotEmpty)
                          Padding(
                            padding: const EdgeInsets.only(top: 4),
                            child: Text(
                              programmes,
                              style: text.bodySmall?.copyWith(
                                color: scheme.onSurfaceVariant,
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                  IconButton(
                    tooltip: 'Hide menu (Tab)',
                    onPressed: onClose,
                    icon: const Icon(Icons.close),
                  ),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 8),
              child: Row(
                children: [
                  IconButton(
                    tooltip: live
                        ? 'Previous channel (PgDn)'
                        : 'Previous (PgDn)',
                    onPressed: onPrevious,
                    icon: const Icon(Icons.skip_previous),
                  ),
                  IconButton(
                    tooltip: live ? 'Next channel (PgUp)' : 'Next (PgUp)',
                    onPressed: onNext,
                    icon: const Icon(Icons.skip_next),
                  ),
                  IconButton(
                    tooltip: 'Last channel (Backspace)',
                    onPressed: onLast,
                    icon: const Icon(Icons.history),
                  ),
                  const Spacer(),
                  ?record,
                ],
              ),
            ),
            TabBar(
              controller: controller,
              isScrollable: false,
              labelPadding: EdgeInsets.zero,
              tabs: [for (final t in tabs) Tab(text: t)],
            ),
            Expanded(
              child: TabBarView(
                controller: controller,
                children: [
                  _StreamTab(
                    loadStats: loadStreamInfo,
                    cacheSecs: cacheSecs,
                    demuxerMaxMb: demuxerMaxMb,
                    onCacheSecs: onCacheSecs,
                    onDemuxerMaxMb: onDemuxerMaxMb,
                    feeds: feeds,
                    current: feed,
                    onFeed: onFeed,
                  ),
                  _ChannelsTab(
                    channels: channels,
                    listed: listed ?? channel,
                    loadFavorites: loadFavorites,
                    onChannel: onChannel,
                  ),
                  _TracksTab(
                    audio: audio,
                    audioSelected: audioSelected,
                    onAudio: onAudio,
                    subtitles: subtitles,
                    subtitleSelected: subtitleSelected,
                    onSubtitle: onSubtitle,
                  ),
                  ListView(children: [_Stats(load: loadInfo)]),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// A row that turns #005577 when it is the current choice, like the bar's
/// selected tag.
class _Choice extends StatelessWidget {
  final String title;
  final bool selected;
  final VoidCallback? onTap;
  const _Choice({
    required this.title,
    required this.selected,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return ListTile(
      dense: true,
      // Opening the menu puts the keyboard on the current choice.
      autofocus: selected,
      selected: selected,
      selectedTileColor: scheme.primary,
      selectedColor: scheme.onPrimary,
      title: Text(title, maxLines: 2, overflow: TextOverflow.ellipsis),
      trailing: selected ? const Icon(Icons.check) : null,
      onTap: onTap,
    );
  }
}

class _Note extends StatelessWidget {
  final String text;
  const _Note(this.text);
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.all(16),
    child: Text(
      text,
      style: TextStyle(color: Theme.of(context).colorScheme.onSurfaceVariant),
    ),
  );
}

class _StreamTab extends StatelessWidget {
  final Future<List<(String, String)>> Function() loadStats;
  final int cacheSecs;
  final int demuxerMaxMb;
  final ValueChanged<int> onCacheSecs;
  final ValueChanged<int> onDemuxerMaxMb;
  final List<Feed>? feeds;
  final Feed current;
  final ValueChanged<Feed> onFeed;

  const _StreamTab({
    required this.loadStats,
    required this.cacheSecs,
    required this.demuxerMaxMb,
    required this.onCacheSecs,
    required this.onDemuxerMaxMb,
    required this.feeds,
    required this.current,
    required this.onFeed,
  });

  Widget _limit(
    String label,
    String unit,
    int current,
    List<int> values,
    ValueChanged<int> onChanged,
  ) {
    final choices = {...values, current}.toList()..sort();
    return ListTile(
      title: Text(label),
      trailing: DropdownButton<int>(
        value: current,
        items: [
          for (final value in choices)
            DropdownMenuItem(value: value, child: Text('$value $unit')),
        ],
        onChanged: (value) {
          if (value != null && value != current) onChanged(value);
        },
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final feeds = this.feeds;
    return ListView(
      children: [
        _Stats(load: loadStats),
        _limit('Cache target', 's', cacheSecs, [
          1,
          3,
          5,
          10,
          20,
          30,
          60,
        ], onCacheSecs),
        _limit('Packet buffer limit', 'MiB', demuxerMaxMb, [
          32,
          64,
          128,
          256,
          512,
        ], onDemuxerMaxMb),
        if (feeds != null && feeds.length > 1) ...[
          const Divider(),
          const _Note('Feeds (A / Shift+A)'),
          for (final f in feeds)
            _Choice(
              title: f.alternate ? f.label : f.channel.name,
              selected: f.sameAs(current),
              onTap: () => onFeed(f),
            ),
        ],
      ],
    );
  }
}

class _ChannelsTab extends StatefulWidget {
  final List<Channel> channels;
  final Channel listed;
  final Future<List<Channel>> Function() loadFavorites;
  final void Function(Channel channel, List<Channel> list) onChannel;
  const _ChannelsTab({
    required this.channels,
    required this.listed,
    required this.loadFavorites,
    required this.onChannel,
  });
  @override
  State<_ChannelsTab> createState() => _ChannelsTabState();
}

class _ChannelsTabState extends State<_ChannelsTab> {
  bool _favorites = false;
  Future<List<Channel>>? _favoriteList;
  static const _rowHeight = 48.0;

  /// Opens with the playing channel a few rows from the top, so it is built
  /// and can take the keyboard focus.
  late final _scroll = ScrollController(
    initialScrollOffset:
        (widget.channels.indexWhere((c) => c.sameAs(widget.listed)) - 3).clamp(
          0,
          1 << 30,
        ) *
        _rowHeight,
  );

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  Widget _list(List<Channel> channels) {
    if (channels.isEmpty) {
      return _Note(
        _favorites
            ? 'No favorite channels yet.'
            : 'No other channels in this list.',
      );
    }
    return ListView.builder(
      controller: _favorites ? null : _scroll,
      itemExtent: _rowHeight,
      itemCount: channels.length,
      itemBuilder: (context, i) {
        final c = channels[i];
        final selected = c.sameAs(widget.listed);
        return _Choice(
          title: _favorites && i < 9 ? 'F${i + 1}  ${c.name}' : c.name,
          selected: selected,
          onTap: selected ? null : () => widget.onChannel(c, channels),
        );
      },
    );
  }

  @override
  Widget build(BuildContext context) => Column(
    children: [
      Padding(
        padding: const EdgeInsets.fromLTRB(16, 8, 16, 8),
        child: SegmentedButton<bool>(
          showSelectedIcon: false,
          segments: const [
            ButtonSegment(value: false, label: Text('This list')),
            ButtonSegment(value: true, label: Text('Favorites')),
          ],
          selected: {_favorites},
          onSelectionChanged: (s) => setState(() {
            _favorites = s.first;
            if (_favorites) _favoriteList ??= widget.loadFavorites();
          }),
        ),
      ),
      Expanded(
        child: !_favorites
            ? _list(widget.channels)
            : FutureBuilder<List<Channel>>(
                future: _favoriteList,
                builder: (context, snapshot) {
                  if (snapshot.hasError) {
                    return const _Note('Favorites could not be loaded.');
                  }
                  if (!snapshot.hasData) {
                    return const Center(child: CircularProgressIndicator());
                  }
                  return _list(snapshot.data!);
                },
              ),
      ),
    ],
  );
}

class _TracksTab extends StatelessWidget {
  final List<TrackChoice> audio;
  final String audioSelected;
  final ValueChanged<String> onAudio;
  final List<TrackChoice> subtitles;
  final String subtitleSelected;
  final ValueChanged<String> onSubtitle;
  const _TracksTab({
    required this.audio,
    required this.audioSelected,
    required this.onAudio,
    required this.subtitles,
    required this.subtitleSelected,
    required this.onSubtitle,
  });

  Widget _heading(BuildContext context, String text) => Padding(
    padding: const EdgeInsets.fromLTRB(16, 12, 16, 4),
    child: Text(text, style: Theme.of(context).textTheme.titleSmall),
  );

  @override
  Widget build(BuildContext context) => ListView(
    children: [
      _heading(context, 'Audio'),
      if (audio.isEmpty) const _Note('No audio tracks yet.'),
      for (final t in audio)
        _Choice(
          title: t.label,
          selected: t.id == audioSelected,
          onTap: () => onAudio(t.id),
        ),
      _heading(context, 'Subtitles'),
      for (final t in subtitles)
        _Choice(
          title: t.label,
          selected: t.id == subtitleSelected,
          onTap: () => onSubtitle(t.id),
        ),
    ],
  );
}

class _Stats extends StatefulWidget {
  final Future<List<(String, String)>> Function() load;
  const _Stats({required this.load});
  @override
  State<_Stats> createState() => _StatsState();
}

class _StatsState extends State<_Stats> {
  List<(String, String)> _rows = [];
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  Future<void> _refresh() async {
    try {
      final rows = await widget.load();
      if (mounted) setState(() => _rows = rows);
    } catch (_) {
      /* The player may be closing. */
    } finally {
      if (mounted) _timer = Timer(const Duration(seconds: 1), _refresh);
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final dim = Theme.of(context).colorScheme.onSurfaceVariant;
    return Padding(
      padding: const EdgeInsets.all(16),
      child: Table(
        columnWidths: const {0: IntrinsicColumnWidth()},
        children: [
          for (final (label, value) in _rows)
            TableRow(
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(0, 3, 16, 3),
                  child: Text(label, style: TextStyle(color: dim)),
                ),
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 3),
                  child: Text(value),
                ),
              ],
            ),
        ],
      ),
    );
  }
}
