import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:media_kit/media_kit.dart' as mk;
import 'package:media_kit_video/media_kit_video.dart' as mkvideo;

import 'package:brentv/error.dart';
import 'package:brentv/library/download_ui.dart';
import 'package:brentv/library/media_library.dart';
import 'package:brentv/library/recording_ui.dart';
import 'package:brentv/models/channel.dart';
import 'package:brentv/models/filters.dart';
import 'package:brentv/models/media_type.dart';
import 'package:brentv/models/settings.dart';
import 'package:brentv/models/view_type.dart';
import 'package:brentv/native_bridge.dart';
import 'package:brentv/playback/embedded/controls.dart';
import 'package:brentv/playback/embedded/options.dart';
import 'package:brentv/playback/embedded/side_menu.dart';
import 'package:brentv/playback/embedded/texture_size.dart';
import 'package:brentv/playback/feeds.dart';
import 'package:brentv/programme_guide.dart';

/// Reopen attempts are bounded until playback makes forward progress.
class ReconnectBudget {
  int attempts = 0;
  Duration? nextDelay() =>
      attempts < 3 ? Duration(seconds: 1 << attempts++) : null;
  void reset() => attempts = 0;
}

/// The embedded player: libmpv drawing into the brenTV window (media_kit),
/// with brenTV's own controls and a side menu for buffering, alternate feeds,
/// channels, tracks and stream details.
class Player extends StatefulWidget {
  final Channel channel;
  final Settings settings;

  /// The ID of the channel as it was listed, when [channel] is its offline
  /// copy or preferred alternate feed.
  final int? navigationId;

  /// The list the channel was picked from, for next/previous channel.
  final List<Channel> siblings;
  const Player({
    super.key,
    required this.channel,
    required this.settings,
    this.siblings = const [],
    this.navigationId,
  });
  @override
  State<StatefulWidget> createState() => _PlayerState();
}

class _PlayerState extends State<Player> with SingleTickerProviderStateMixin {
  late mk.Player player = mk.Player();
  late mkvideo.VideoController videoController = mkvideo.VideoController(
    player,
    configuration: mkvideo.VideoControllerConfiguration(
      hwdec: embeddedHwdec(widget.settings),
    ),
  );
  late final GlobalKey<mkvideo.VideoState> key =
      GlobalKey<mkvideo.VideoState>();
  late Channel channel = widget.channel;
  late Feed feed = Feed(channel, channel.url!);
  bool switching = false;
  int playbackGeneration = 0;
  int? _reconnectingGeneration;
  final reconnectBudget = ReconnectBudget();
  Duration? lastPosition;
  Duration recoveryProgress = Duration.zero;
  Timer? idleCheck;
  bool checkingIdle = false;
  bool exhausted = false;
  bool _openFailed = false;
  bool opening = true;
  bool exiting = false;
  Future<void>? _exitFuture;
  bool fill = false;
  ({Size source, Size? output})? _textureRequest;
  Timer? _textureCheck;
  int _textureRetries = 0;
  bool _watchingTexture = false;
  List<StreamSubscription> subscriptions = [];
  late final _guide = ProgrammeGuide(
    (id) => NativeBridge.instance.getNowNext(id),
  );
  (String?, String) _programmes = (null, '');

  /// The channel as listed in [_siblings]; [channel] may be its offline copy
  /// or preferred feed.
  late Channel _listed = _initialListed();

  /// The list entry next/previous navigate from (tests read it).
  int? get navigationId => _listed.id;
  late List<Channel> _siblings = _playable(widget.siblings);
  ({Channel channel, List<Channel> siblings})? _previous;

  /// The original stream and local alternate feeds for the listed item.
  List<Feed>? _feeds;
  int _feedRequest = 0;
  late int _cacheSecs = widget.settings.cacheSecs;
  late int _demuxerMaxMb = widget.settings.demuxerMaxMb;
  final _failedAlternates = <int?>{};

  Map<String, String>? _latencySnapshot;
  bool _armingRecord = false, _recordProbe = false;
  bool _resumeRecordingPending = false;
  int? _recordedChannel;

  bool _menuOpen = false;
  late final TabController _tabs;
  final _focus = FocusNode(debugLabel: 'player');
  final _menuScope = FocusScopeNode(debugLabel: 'player menu');
  bool _controlsVisible = true;
  bool _overBars = false;
  Timer? _hideTimer;
  String? _message;
  Timer? _messageTimer;
  bool _fullscreen = false;
  String _numberInput = '';
  Timer? _numberTimer;
  double _volumeBeforeMute = 100;

  List<Channel> _playable(List<Channel> channels) => channels
      .where((c) => c.isPlayable && (!c.transient || c.isLocal))
      .toList();

  bool get _live => channel.mediaType == MediaType.livestream;

  Channel _initialListed() {
    final id = widget.navigationId;
    if (id != null) {
      for (final c in widget.siblings) {
        if (c.id == id) return c;
      }
    }
    return widget.channel;
  }

  Future<void> _reloadGuide() async {
    _guide.setActive(false);
    _guide.invalidate();
    try {
      final settings = await NativeBridge.instance.getSettings();
      if (!mounted || exiting) return;
      widget.settings.showProgrammes = settings.showProgrammes;
      widget.settings.guidePlayerTitles = settings.guidePlayerTitles;
      widget.settings.enableXmltv = settings.enableXmltv;
      _guide.setVisible([channel]);
      _guide.setActive(guideEnabled(channel, widget.settings, player: true));
      _programmeChanged();
    } catch (_) {
      /* Keep guide requests stopped when settings cannot be read. */
    }
  }

  void _programmeChanged() {
    if (!mounted || exiting) return;
    final programmes = guideEnabled(channel, widget.settings, player: true)
        ? _guide.describe(channel.id)
        : (null, '');
    if (programmes == _programmes) return;
    setState(() => _programmes = programmes);
  }

  void _refresh() {
    if (mounted && !exiting) setState(() {});
  }

  @override
  void initState() {
    super.initState();
    _tabs = TabController(length: PlayerMenu.tabs.length, vsync: this);
    _guide.addListener(_programmeChanged);
    subscriptions.add(
      NativeBridge.instance.catalogChanges.listen((_) => _reloadGuide()),
    );
    MediaLibrary.instance.closePlayer = onExit;
    mk.MediaKit.ensureInitialized();
    _showControls();
    initAsync();
  }

  Future<void> initAsync() async {
    try {
      await player.setPlaylistMode(mk.PlaylistMode.none);
      await _applyOptions();
    } catch (_) {
      if (mounted && !exiting) {
        opening = false;
        _showOpenFailure();
      }
      return;
    }
    if (!mounted || exiting) return;
    if (Platform.isLinux) {
      videoController.rect.addListener(_checkTexture);
      _watchingTexture = true;
    }
    subscriptions.addAll([
      player.stream.width.listen((_) => _refresh()),
      player.stream.height.listen((_) => _refresh()),
      if (Platform.isLinux) player.stream.videoParams.listen((_) => _refresh()),
      player.stream.tracks.listen((_) => _refresh()),
      player.stream.track.listen((_) => _refresh()),
      player.stream.buffering.listen((_) => _refresh()),
      player.stream.playing.listen((playing) {
        if (!playing &&
            !switching &&
            !exiting &&
            mounted &&
            player.state.position > Duration.zero) {
          unawaited(_savePosition());
        }
        // Paused, the controls stay; playing again, they hide after a while.
        if (mounted && !exiting) _showControls();
      }),
    ]);
    // media_kit can report playing=true after libmpv has failed an open.
    // Native idle is authoritative; error-level logs can be recoverable.
    idleCheck = Timer.periodic(const Duration(seconds: 1), (_) async {
      if (checkingIdle ||
          opening ||
          switching ||
          _reconnectingGeneration == playbackGeneration ||
          exiting ||
          !mounted ||
          player.platform is! mk.NativePlayer) {
        return;
      }
      checkingIdle = true;
      final generation = playbackGeneration;
      try {
        final idle = await (player.platform as mk.NativePlayer).getProperty(
          'idle-active',
        );
        if (mounted &&
            !exiting &&
            !opening &&
            !switching &&
            generation == playbackGeneration) {
          if (_live && (idle == 'yes' || player.state.completed)) {
            onDisconnect();
          } else if (!_live && idle == 'yes' && !player.state.completed) {
            _showOpenFailure();
          }
        }
      } catch (_) {
        // Disposal can race an outstanding property request.
      } finally {
        checkingIdle = false;
      }
    });
    subscriptions.add(
      player.stream.position.listen((position) {
        if (opening || switching || exiting) return;
        if (_resumeRecordingPending && position > Duration.zero) {
          _resumeRecordingPending = false;
          unawaited(MediaLibrary.instance.resumePlayerRecordings());
        }
        if (!_openFailed && channel.mediaType == MediaType.movie) {
          NativeBridge.instance.checkpointMovie(channel, position.inSeconds);
        }
        final previous = lastPosition;
        if (previous == null) {
          lastPosition = position;
          return;
        }
        if (position > previous) {
          recoveryProgress += position - previous;
          lastPosition = position;
          if (recoveryProgress >= const Duration(seconds: 3)) {
            reconnectBudget.reset();
            exhausted = false;
          }
        }
      }),
    );
    subscriptions.add(
      player.stream.completed.listen((completed) {
        if (completed && _live) onDisconnect();
      }),
    );
    final position = await _savedPosition(channel);
    if (!mounted || exiting) return;
    _loadFeeds();
    final started = await _startPlayback(position);
    if (!started) onDisconnect();
  }

  Future<Duration?> _savedPosition(Channel target) async {
    if (target.mediaType != MediaType.movie || target.transient) return null;
    try {
      final seconds = await NativeBridge.instance.getMoviePosition(target.id!);
      return seconds == null ? null : Duration(seconds: seconds);
    } catch (_) {
      return null;
    }
  }

  Future<void> _savePosition() async {
    if (channel.mediaType != MediaType.movie ||
        channel.transient ||
        opening ||
        lastPosition == null ||
        player.state.position <= Duration.zero ||
        _openFailed) {
      return;
    }
    try {
      await NativeBridge.instance.setMoviePosition(
        channel.id!,
        player.state.position.inSeconds,
      );
    } catch (_) {
      // A history write must not block switching or closing the player.
    }
  }

  /// The user's mpv settings, as libmpv properties.
  Future<void> _applyOptions() async {
    final native = player.platform;
    if (native is! mk.NativePlayer) return;
    final properties = embeddedMpvProperties(widget.settings);
    if (Platform.isLinux && !properties.containsKey('hwdec-codecs')) {
      // MPEG-2 broadcast video can use the GPU, but mpv omits it from its
      // default codec list. Keep the installed libmpv's other defaults.
      final codecs = await native.getProperty('hwdec-codecs');
      if (codecs.isNotEmpty &&
          codecs != 'all' &&
          !codecs.split(',').contains('mpeg2video')) {
        await native.setProperty('hwdec-codecs', '$codecs,mpeg2video');
      }
    }
    for (final option in properties.entries) {
      try {
        await native.setProperty(option.key, option.value);
      } catch (_) {
        /* An unknown option from Extra mpv arguments. */
      }
    }
    _cacheSecs =
        double.tryParse(await native.getProperty('cache-secs'))?.round() ??
        _cacheSecs;
    final bytes = int.tryParse(await native.getProperty('demuxer-max-bytes'));
    if (bytes != null) _demuxerMaxMb = (bytes / (1 << 20)).round();
  }

  Future<void> _setBuffer({int? seconds, int? mebibytes}) async {
    final native = player.platform;
    if (exiting || native is! mk.NativePlayer) return;
    try {
      if (seconds != null) {
        await native.setProperty('cache-secs', '$seconds');
        await native.setProperty('demuxer-readahead-secs', '$seconds');
        if (mounted && !exiting) setState(() => _cacheSecs = seconds);
      }
      if (mebibytes != null) {
        await native.setProperty('demuxer-max-bytes', '${mebibytes}MiB');
        if (mounted && !exiting) setState(() => _demuxerMaxMb = mebibytes);
      }
    } catch (_) {
      // The player can close while an adjustment is pending.
    }
  }

  /// Live TV uses mpv's low-latency profile when the setting asks for it;
  /// movies get the saved options back.
  Future<void> _applyLatency() async {
    final native = player.platform;
    if (native is! mk.NativePlayer) return;
    final wanted = widget.settings.lowLatency && _live;
    if (wanted && _latencySnapshot == null) {
      final snapshot = <String, String>{};
      for (final option in lowLatencyOptions) {
        snapshot[option] = await native.getProperty(option);
      }
      _latencySnapshot = snapshot;
      await native.command(['apply-profile', 'low-latency']);
    } else if (!wanted && _latencySnapshot != null) {
      final snapshot = _latencySnapshot!;
      _latencySnapshot = null;
      for (final option in snapshot.entries) {
        await native.setProperty(option.key, option.value);
      }
    }
  }

  void onDisconnect() async {
    final generation = playbackGeneration;
    if (!mounted ||
        exiting ||
        switching ||
        opening ||
        exhausted ||
        _reconnectingGeneration == generation ||
        _armingRecord) {
      return;
    }
    if (!_live) {
      _showOpenFailure();
      return;
    }
    _reconnectingGeneration = generation;
    try {
      while (true) {
        final delay = reconnectBudget.nextDelay();
        if (delay == null) {
          await _tryAlternate();
          return;
        }
        _showMessage('Reconnecting (${reconnectBudget.attempts}/3)');
        await Future<void>.delayed(delay);
        if (!mounted ||
            exiting ||
            switching ||
            _armingRecord ||
            generation != playbackGeneration) {
          return;
        }
        if (await _startPlayback(null)) return;
      }
    } finally {
      if (_reconnectingGeneration == generation) {
        _reconnectingGeneration = null;
      }
    }
  }

  void _showOpenFailure() {
    if (_openFailed) return;
    _openFailed = true;
    _showMessage('Unable to open this stream.');
  }

  /// After three failed reconnects, the next alternate feed that hasn't
  /// failed yet, like the external mpv player.
  Future<void> _tryAlternate() async {
    _failedAlternates.add(channel.id);
    final next = (_feeds ?? const <Feed>[])
        .where((f) => !_failedAlternates.contains(f.channel.id))
        .firstOrNull;
    if (next == null) {
      exhausted = true;
      _showMessage(
        'Stream unavailable. Try another channel.',
        milliseconds: 8000,
      );
      return;
    }
    _showMessage('Trying alternate feed');
    if (!await switchFeed(next, fallback: true) && mounted && !exiting) {
      exhausted = true;
      _showMessage(
        'Stream unavailable. Try another channel.',
        milliseconds: 8000,
      );
    }
  }

  /// Saves the stream the player is showing to [file], or stops when null.
  Future<bool> _record(String? file) async {
    if (player.platform is! mk.NativePlayer) return false;
    final native = player.platform as mk.NativePlayer;
    try {
      if (file == null) {
        await native.setProperty('stream-record', '');
        if (_recordProbe) {
          // Back to the low-latency profile's fast open for the next channel.
          _recordProbe = false;
          await native.setProperty('demuxer-lavf-probe-info', 'nostreams');
          await native.setProperty('demuxer-lavf-analyzeduration', '0.1');
        }
        return true;
      }
      if (exiting || opening || switching || _armingRecord) return false;
      if (!widget.settings.lowLatency || !_live) {
        await native.setProperty('stream-record', file);
        return true;
      }
      // The low-latency profile opens a stream without reading its codec
      // details, which mpv's recorder needs: open it again with them.
      _armingRecord = true;
      try {
        _recordProbe = true;
        await native.setProperty('demuxer-lavf-probe-info', 'auto');
        await native.setProperty('demuxer-lavf-analyzeduration', '0.5');
        await native.setProperty('stream-record', file);
        if (await _startPlayback(null, recording: true)) return true;
      } finally {
        _armingRecord = false;
      }
      await _record(null);
      return false;
    } catch (_) {
      return false;
    }
  }

  Future<bool> _startPlayback(
    Duration? startPosition, {
    bool recording = false,
  }) async {
    final generation = playbackGeneration;
    if (!mounted || exiting) return false;
    opening = true;
    _openFailed = false;
    try {
      if (!recording) {
        // Opening again would overwrite the file the player is recording into.
        await _record(null);
        if (_recordedChannel != null) {
          unawaited(
            MediaLibrary.instance.playerStreamEnded(
              reloading: _recordedChannel == channel.id,
            ),
          );
        }
      }
      _recordedChannel = channel.id;
      final headers =
          channel.playbackHeaders ??
          (channel.id == null
              ? null
              : await NativeBridge.instance.getChannelHeaders(channel.id!));
      if (!mounted || exiting || generation != playbackGeneration) return false;
      if (!recording) await _applyLatency();
      if (!mounted || exiting || generation != playbackGeneration) return false;
      lastPosition = null;
      recoveryProgress = Duration.zero;
      await player.open(
        mk.Media(
          feed.url,
          start: startPosition,
          httpHeaders: headers == null
              ? null
              : {
                  if (headers.referrer != null) 'Referer': headers.referrer!,
                  if (headers.httpOrigin != null) 'Origin': headers.httpOrigin!,
                  if (headers.userAgent != null)
                    'User-Agent': headers.userAgent!,
                },
        ),
      );
      if (!mounted || exiting || generation != playbackGeneration) return false;
      MediaLibrary.instance.playerRecord = _record;
      _resumeRecordingPending = !recording;
      _guide.setVisible([channel]);
      _guide.setActive(guideEnabled(channel, widget.settings, player: true));
      _programmeChanged();
      return true;
    } catch (_) {
      return false;
    } finally {
      if (generation == playbackGeneration) {
        opening = false;
        _refresh();
      }
    }
  }

  /// Plays [chosen]: another feed of this channel, or another
  /// channel. [onCommit] runs once the switch is certain (the provider
  /// connection is available). Returns whether it switched.
  Future<bool> switchFeed(
    Feed chosen, {
    bool fallback = false,
    VoidCallback? onCommit,
  }) async {
    if (!mounted || switching || opening || exiting || _armingRecord) {
      return false;
    }
    switching = true;
    var committed = false;
    var started = false;
    try {
      final sameChannel = chosen.channel.sameAs(channel);
      Duration? position;
      if (!sameChannel) {
        await _savePosition();
        position = await _savedPosition(chosen.channel);
        if (!mounted || exiting) return false;
        if (!await prepareLibraryPlayback(context, chosen.channel)) {
          return false;
        }
      } else if (channel.mediaType == MediaType.movie) {
        position = _openFailed
            ? await _savedPosition(channel)
            : player.state.position;
      }
      if (!mounted || exiting) return false;
      playbackGeneration++;
      reconnectBudget.reset();
      exhausted = false;
      if (!fallback) _failedAlternates.clear();
      committed = true;
      setState(() {
        onCommit?.call();
        channel = chosen.channel;
        feed = chosen;
      });
      if (!sameChannel && !chosen.channel.transient) {
        unawaited(
          NativeBridge.instance
              .addLastWatched(chosen.channel.id!)
              .catchError((_) {}),
        );
      }
      _programmeChanged();
      started = await _startPlayback(position);
    } catch (_) {
      if (mounted) await Error.handleError(context, 'Unable to switch feeds.');
    } finally {
      switching = false;
      _refresh();
      if (committed && !started) onDisconnect();
    }
    return committed;
  }

  Future<void> _chooseFeed(Feed f) async {
    if (f.sameAs(feed) && !exhausted && !_openFailed) return;
    if (await switchFeed(f)) _showMessage(f.label);
  }

  Future<void> _loadFeeds() async {
    final request = ++_feedRequest;
    final target = channel;
    final id = target.id;
    final original = Feed(target, target.url!);
    _feeds = [original];
    if (id == null || !_live) return;
    final alternates = await NativeBridge.instance
        .getAlternates(id)
        .catchError((_) => <Channel>[]);
    if (!mounted || exiting || request != _feedRequest) return;
    setState(
      () => _feeds = [
        original,
        for (final alt in alternates)
          if (alt.id != id && alt.isPlayable)
            Feed(alt, alt.url!, alternate: true),
      ],
    );
  }

  /// A/Shift+A: the next or previous alternate feed, like the external mpv.
  Future<void> _cycleFeed(int delta) async {
    final feeds = _feeds;
    if (feeds == null || feeds.length < 2) {
      _showMessage('No alternate feeds for this channel');
      return;
    }
    final index = feeds.indexWhere((f) => f.channel.sameAs(channel));
    await _chooseFeed(feeds[(index + delta) % feeds.length]);
  }

  Future<List<(String, String)>> _streamInfo() async {
    final rate = channel.isLocal
        ? null
        : int.tryParse(await _property('cache-speed'));
    final buffered = double.tryParse(await _property('demuxer-cache-duration'));
    return [
      (
        'Input rate',
        rate == null || rate < 0
            ? 'Unavailable'
            : '${(rate * 8 / 1e6).toStringAsFixed(1)} Mb/s',
      ),
      (
        'Buffered',
        buffered == null ? 'Unavailable' : '${buffered.toStringAsFixed(1)} s',
      ),
    ];
  }

  /// Plays [next] as a channel from [siblings] (or the current list).
  Future<void> _changeChannel(Channel next, {List<Channel>? siblings}) async {
    if (switching || exiting) return;
    if (next.sameAs(_listed)) {
      if (siblings != null) _siblings = _playable(siblings);
      _showMessage(next.name);
      return;
    }
    final generation = playbackGeneration;
    final resolved = await preferredChannel(await offlineChannel(next));
    if (!mounted || exiting || switching || generation != playbackGeneration) {
      return;
    }
    final previous = (channel: _listed, siblings: _siblings);
    final switched = await switchFeed(
      Feed(resolved, resolved.url!),
      onCommit: () {
        _previous = previous;
        _listed = next;
        if (siblings != null) _siblings = _playable(siblings);
      },
    );
    if (!switched || !mounted) return;
    _loadFeeds();
    _showMessage(next.name);
  }

  Future<void> adjacent(int delta) async {
    if (switching || exiting) return;
    final index = _siblings.indexWhere((c) => c.sameAs(_listed));
    if (index < 0 || _siblings.length < 2) return;
    await _changeChannel(_siblings[(index + delta) % _siblings.length]);
  }

  Future<void> _lastChannel() async {
    final previous = _previous;
    if (previous == null) {
      _showMessage('No previous channel yet');
      return;
    }
    await _changeChannel(previous.channel, siblings: previous.siblings);
  }

  Future<List<Channel>> _favorites() async {
    final sources = await NativeBridge.instance.getEnabledSourcesMinimal();
    return (await NativeBridge.instance.getAllChannels(
      Filters(
        sourceIds: sources,
        mediaTypes: [MediaType.livestream],
        viewType: ViewType.favorites,
      ),
    )).where((c) => c.id != null && c.isPlayable).toList();
  }

  Future<void> _favorite(int number) async {
    try {
      final favorites = await _favorites();
      if (number > favorites.length) {
        _showMessage('Favorite $number is not set');
        return;
      }
      await _changeChannel(favorites[number - 1], siblings: favorites);
    } catch (_) {
      _showMessage('Favorites could not be loaded');
    }
  }

  Future<void> _numberGo() async {
    _numberTimer?.cancel();
    final number = int.tryParse(_numberInput);
    _numberInput = '';
    _showMessage('');
    if (number == null || number < 1) return;
    try {
      final sources = await NativeBridge.instance.getEnabledSourcesMinimal();
      final channels = await NativeBridge.instance.getChannels(
        Filters(
          sourceIds: sources,
          mediaTypes: [MediaType.livestream],
          viewType: ViewType.all,
          page: (number - 1) ~/ 36 + 1,
        ),
      );
      final index = (number - 1) % 36;
      if (index >= channels.length) {
        _showMessage('No channel at position $number');
        return;
      }
      await _changeChannel(channels[index], siblings: channels);
    } catch (_) {
      _showMessage('Channels could not be loaded');
    }
  }

  void _numberKey(String digit) {
    if (_numberInput.length < 6) _numberInput += digit;
    _showNumberInput();
  }

  void _showNumberInput() {
    _numberTimer?.cancel();
    _numberTimer = Timer(const Duration(seconds: 5), () => _numberInput = '');
    _showMessage(
      'Channel $_numberInput (provider order) · Enter to play',
      milliseconds: 5000,
    );
  }

  Future<String> _property(String name) async {
    final native = player.platform;
    if (native is! mk.NativePlayer || exiting) return '';
    try {
      return await native.getProperty(name);
    } catch (_) {
      return '';
    }
  }

  Future<List<(String, String)>> _info() async {
    String number(String v, int digits) {
      final n = double.tryParse(v);
      return n == null ? '' : n.toStringAsFixed(digits);
    }

    final w = await _property('video-params/w');
    final h = await _property('video-params/h');
    final codec = await _property('video-format');
    final fps = number(
      (await _property('estimated-vf-fps')).isNotEmpty
          ? await _property('estimated-vf-fps')
          : await _property('container-fps'),
      2,
    );
    final bitrate = double.tryParse(await _property('video-bitrate'));
    final audio = await _property('audio-codec-name');
    final channels = await _property('audio-params/channel-count');
    final hwdec = await _property('hwdec-current');
    final dropped = await _property('frame-drop-count');
    final decoderDropped = await _property('decoder-frame-drop-count');
    final cache = number(await _property('demuxer-cache-duration'), 1);
    return [
      ('Feed', channel.name),
      if (w.isNotEmpty && h.isNotEmpty)
        ('Video', [('$w×$h'), if (codec.isNotEmpty) codec].join(' · ')),
      if (fps.isNotEmpty) ('Frame rate', '$fps fps'),
      if (bitrate != null && bitrate > 0)
        ('Bitrate', '${(bitrate / 1e6).toStringAsFixed(1)} Mb/s'),
      if (audio.isNotEmpty)
        ('Audio', [audio, if (channels.isNotEmpty) '$channels ch'].join(' · ')),
      if (hwdec.isNotEmpty)
        ('Decoding', hwdec == 'no' ? 'Software' : 'Hardware ($hwdec)'),
      if (dropped.isNotEmpty || decoderDropped.isNotEmpty)
        (
          'Dropped frames',
          '${dropped.isEmpty ? 0 : dropped} shown · ${decoderDropped.isEmpty ? 0 : decoderDropped} decoded',
        ),
      if (cache.isNotEmpty) ('Buffered', '$cache s'),
    ];
  }

  Future<void> _showInfo() async {
    final rows = {for (final (k, v) in await _info()) k: v};
    final programmes = _programmes.$2;
    _showMessage(
      [
        [
          rows['Feed'],
          rows['Video'],
          rows['Frame rate'],
          rows['Bitrate'],
          rows['Decoding'],
        ].whereType<String>().join(' · '),
        if (programmes.isNotEmpty) programmes,
      ].join('\n'),
      milliseconds: 5000,
    );
  }

  void _showMessage(String text, {int milliseconds = 3000}) {
    if (!mounted || exiting) return;
    _messageTimer?.cancel();
    setState(() => _message = text.isEmpty ? null : text);
    if (text.isEmpty) return;
    _messageTimer = Timer(Duration(milliseconds: milliseconds), () {
      if (mounted) setState(() => _message = null);
    });
  }

  void _showControls() {
    _hideTimer?.cancel();
    if (!_controlsVisible) setState(() => _controlsVisible = true);
    _hideTimer = Timer(const Duration(seconds: 3), () {
      if (!mounted || _menuOpen || _overBars || !player.state.playing) return;
      setState(() => _controlsVisible = false);
    });
  }

  void _toggleMenu([int? tab]) {
    final open = !_menuOpen || (tab != null && tab != _tabs.index);
    if (tab != null) _tabs.index = tab;
    setState(() => _menuOpen = open);
    if (open) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _menuOpen && !_menuScope.hasFocus) {
          _menuScope.requestFocus();
        }
      });
    } else {
      _focus.requestFocus();
      _showControls();
    }
  }

  Future<void> _toggleFullscreen() async {
    final enter = !_fullscreen;
    setState(() => _fullscreen = enter);
    try {
      if (enter) {
        await mkvideo.defaultEnterNativeFullscreen();
      } else {
        await mkvideo.defaultExitNativeFullscreen();
      }
    } catch (_) {}
  }

  void _setVolume(double volume) => player.setVolume(volume.clamp(0, 100));

  void _toggleMute() {
    final volume = player.state.volume;
    if (volume > 0) {
      _volumeBeforeMute = volume;
      _setVolume(0);
    } else {
      _setVolume(_volumeBeforeMute > 0 ? _volumeBeforeMute : 100);
    }
  }

  void _seek(int seconds) {
    if (_live && player.state.duration == Duration.zero) return;
    player.seek(player.state.position + Duration(seconds: seconds));
  }

  void _toggleRecord() {
    if (Platform.isLinux && _live) toggleRecording(context, channel);
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (event is KeyUpEvent) return KeyEventResult.ignored;
    final keyboard = HardwareKeyboard.instance;
    if (keyboard.isControlPressed ||
        keyboard.isAltPressed ||
        keyboard.isMetaPressed) {
      // Ctrl+= and friends zoom the UI.
      return KeyEventResult.ignored;
    }
    final key = event.logicalKey;
    final repeat = event is KeyRepeatEvent;
    final shift = keyboard.isShiftPressed;
    // Inside the menu, arrows, Enter and Space move and choose.
    final inMenu = _menuOpen && _menuScope.hasFocus;
    bool done(void Function() action) {
      action();
      return true;
    }

    final handled = switch (key) {
      LogicalKeyboardKey.arrowUp when !inMenu => done(
        () => _setVolume(player.state.volume + 5),
      ),
      LogicalKeyboardKey.arrowDown when !inMenu => done(
        () => _setVolume(player.state.volume - 5),
      ),
      LogicalKeyboardKey.arrowLeft when !inMenu => done(() => _seek(-5)),
      LogicalKeyboardKey.arrowRight when !inMenu => done(() => _seek(5)),
      _ when repeat => false,
      LogicalKeyboardKey.tab when !_menuOpen => done(_toggleMenu),
      LogicalKeyboardKey.contextMenu => done(_toggleMenu),
      LogicalKeyboardKey.escape => done(() {
        if (_numberInput.isNotEmpty) {
          _numberInput = '';
          _showMessage('');
        } else if (_menuOpen) {
          _toggleMenu();
        } else if (_fullscreen) {
          _toggleFullscreen();
        } else {
          onExit();
        }
      }),
      LogicalKeyboardKey.keyQ => done(onExit),
      LogicalKeyboardKey.pageUp ||
      LogicalKeyboardKey.channelUp ||
      LogicalKeyboardKey.mediaTrackNext => done(() => adjacent(1)),
      LogicalKeyboardKey.pageDown ||
      LogicalKeyboardKey.channelDown ||
      LogicalKeyboardKey.mediaTrackPrevious => done(() => adjacent(-1)),
      LogicalKeyboardKey.keyA => done(() => _cycleFeed(shift ? -1 : 1)),
      LogicalKeyboardKey.keyI => done(_showInfo),
      LogicalKeyboardKey.keyR when widget.settings.keyboardShortcuts && _live =>
        done(_toggleRecord),
      LogicalKeyboardKey.backspace => done(() {
        if (_numberInput.isNotEmpty) {
          _numberInput = _numberInput.substring(0, _numberInput.length - 1);
          if (_numberInput.isEmpty) {
            _showMessage('');
          } else {
            _showNumberInput();
          }
        } else {
          _lastChannel();
        }
      }),
      LogicalKeyboardKey.enter || LogicalKeyboardKey.numpadEnter
          when _numberInput.isNotEmpty =>
        done(_numberGo),
      LogicalKeyboardKey.space when !inMenu => done(player.playOrPause),
      LogicalKeyboardKey.keyP ||
      LogicalKeyboardKey.mediaPlayPause => done(player.playOrPause),
      LogicalKeyboardKey.mediaPlay => done(player.play),
      LogicalKeyboardKey.mediaPause => done(player.pause),
      LogicalKeyboardKey.keyM => done(_toggleMute),
      LogicalKeyboardKey.keyF => done(_toggleFullscreen),
      LogicalKeyboardKey.keyZ => done(toggleZoom),
      _ => false,
    };
    if (handled) return KeyEventResult.handled;
    if (repeat) return KeyEventResult.ignored;
    const functionKeys = [
      LogicalKeyboardKey.f1,
      LogicalKeyboardKey.f2,
      LogicalKeyboardKey.f3,
      LogicalKeyboardKey.f4,
      LogicalKeyboardKey.f5,
      LogicalKeyboardKey.f6,
      LogicalKeyboardKey.f7,
      LogicalKeyboardKey.f8,
      LogicalKeyboardKey.f9,
    ];
    final favorite = functionKeys.indexOf(key);
    if (favorite >= 0) {
      _favorite(favorite + 1);
      return KeyEventResult.handled;
    }
    final character = event.character;
    if (character != null && RegExp(r'^\d$').hasMatch(character)) {
      if (widget.settings.numberKeySwitching) {
        _numberKey(character);
      } else if (character == '9' || character == '0') {
        _setVolume(player.state.volume + (character == '0' ? 5 : -5));
      } else {
        return KeyEventResult.ignored;
      }
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  void dispose() {
    MediaLibrary.instance.playing = null;
    MediaLibrary.instance.closePlayer = null;
    MediaLibrary.instance.playerRecord = null;
    _guide.dispose();
    idleCheck?.cancel();
    _hideTimer?.cancel();
    _messageTimer?.cancel();
    _numberTimer?.cancel();
    _textureCheck?.cancel();
    if (_watchingTexture) videoController.rect.removeListener(_checkTexture);
    _tabs.dispose();
    _focus.dispose();
    _menuScope.dispose();
    for (final s in subscriptions) {
      s.cancel();
    }
    // Once the player is gone it has closed the file it was recording into.
    player.dispose().whenComplete(MediaLibrary.instance.playerStreamEnded);
    super.dispose();
  }

  String _trackLabel(String id, String? title, String? language) {
    if (id == 'auto') return 'Auto';
    if (id == 'no') return 'Off';
    final parts = [?language, ?title];
    return parts.isEmpty ? 'Track $id' : '${parts.join(' · ')} ($id)';
  }

  Future<void> onExit() => _exitFuture ??= _exit();

  Future<void> _exit() async {
    exiting = true;
    final saved = _savePosition();
    try {
      // A scheduled recording waits for the player's connection to close.
      await player.stop();
    } catch (_) {
      // The route can be disposed while the player is stopping.
    }
    await saved;
    if (_fullscreen) {
      _fullscreen = false;
      try {
        await mkvideo.defaultExitNativeFullscreen();
      } catch (_) {}
    }
    if (!mounted) return;
    final route = ModalRoute.of(context);
    if (route?.isCurrent == true) {
      Navigator.of(context).pop();
    } else if (route != null) {
      Navigator.of(context).removeRoute(route);
    }
  }

  void toggleZoom() => setState(() => fill = !fill);

  void _fitTexture(Size viewport) {
    if (!Platform.isLinux) return;
    final params = player.state.videoParams;
    final width = params.dw, height = params.dh;
    if (width == null || height == null || width <= 0 || height <= 0) return;
    final rotated = params.rotate == 90 || params.rotate == 270;
    final source = Size(
      (rotated ? height : width).toDouble(),
      (rotated ? width : height).toDouble(),
    );
    final output = fittedTextureSize(source, viewport, fill: fill);
    final request = (source: source, output: output);
    final previous = _textureRequest;
    if (request == previous) return;
    _textureRequest = request;
    _textureRetries = 0;
    WidgetsBinding.instance.addPostFrameCallback(
      // media_kit resets its native texture when the source size changes.
      // Clear its cached override if the new source needs the same size.
      (_) => _applyTexture(
        request,
        clear: output != null && output == previous?.output,
      ),
    );
  }

  Future<void> _applyTexture(
    ({Size source, Size? output}) request, {
    required bool clear,
  }) async {
    bool current() => mounted && !exiting && _textureRequest == request;
    if (!current()) return;
    final output = request.output;
    try {
      if (clear) {
        await videoController.setSize();
        if (!current()) return;
      }
      await videoController.setSize(
        width: output?.width.toInt(),
        height: output?.height.toInt(),
      );
    } catch (_) {
      // Playback can close while the texture resize is pending.
    }
  }

  /// media_kit's own source-size reset can land after this player's resize
  /// and leave the texture at full source size. The reported texture size
  /// shows it; resize again, a few times at most per request.
  void _checkTexture() {
    _textureCheck?.cancel();
    _textureCheck = Timer(const Duration(milliseconds: 250), () {
      final request = _textureRequest;
      final size = videoController.rect.value?.size;
      if (request == null || request.output == null) return;
      if (size != request.source || _textureRetries >= 3) return;
      _textureRetries++;
      _applyTexture(request, clear: true);
    });
  }

  Widget _bar(Widget child, {required bool visible}) => AnimatedOpacity(
    opacity: visible ? 1 : 0,
    duration: const Duration(milliseconds: 150),
    child: IgnorePointer(
      ignoring: !visible,
      child: MouseRegion(
        onEnter: (_) => _overBars = true,
        onExit: (_) {
          _overBars = false;
          _showControls();
        },
        child: ExcludeFocus(excluding: !visible, child: child),
      ),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final live = _live;
    final record = Platform.isLinux && live && channel.id != null
        ? RecordControl(channel: channel)
        : null;
    final showBars = _controlsVisible || _menuOpen;
    final windowWidth = MediaQuery.sizeOf(context).width;
    final menuWidth = windowWidth.clamp(0.0, playerMenuWidth);
    final videoInset = _menuOpen && windowWidth >= 760 ? menuWidth : 0.0;
    final width = player.state.width, height = player.state.height;
    final tracks = player.state.tracks;
    final canSwitch =
        _siblings.length > 1 &&
        _siblings.any((candidate) => candidate.sameAs(_listed));
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, result) {
        if (!didPop) onExit();
      },
      child: Focus(
        focusNode: _focus,
        autofocus: true,
        onKeyEvent: _onKey,
        child: Scaffold(
          backgroundColor: Colors.black,
          body: MouseRegion(
            cursor: showBars ? MouseCursor.defer : SystemMouseCursors.none,
            onHover: (_) => _showControls(),
            child: Stack(
              children: [
                Positioned(
                  left: 0,
                  top: 0,
                  bottom: 0,
                  right: videoInset,
                  child: Listener(
                    onPointerSignal: (event) {
                      if (event is PointerScrollEvent) {
                        _setVolume(
                          player.state.volume +
                              (event.scrollDelta.dy < 0 ? 5 : -5),
                        );
                      }
                    },
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () {
                        _focus.requestFocus();
                        _showControls();
                      },
                      onDoubleTap: _toggleFullscreen,
                      onSecondaryTap: _toggleMenu,
                      child: LayoutBuilder(
                        builder: (context, constraints) {
                          _fitTexture(
                            constraints.biggest *
                                MediaQuery.devicePixelRatioOf(context),
                          );
                          return mkvideo.Video(
                            key: key,
                            controller: videoController,
                            controls: mkvideo.NoVideoControls,
                            fit: fill ? BoxFit.cover : BoxFit.contain,
                            // Live TV keeps playing behind other windows.
                            pauseUponEnteringBackgroundMode: false,
                          );
                        },
                      ),
                    ),
                  ),
                ),
                if (opening || switching || player.state.buffering)
                  Positioned(
                    left: 0,
                    top: 0,
                    bottom: 0,
                    right: videoInset,
                    child: const IgnorePointer(
                      child: Center(child: CircularProgressIndicator()),
                    ),
                  ),
                Positioned(
                  left: 0,
                  top: 0,
                  right: videoInset,
                  child: _bar(
                    visible: showBars,
                    PlayerTopBar(
                      title: channel.name,
                      detail: _programmes.$1,
                      menuOpen: _menuOpen,
                      onBack: onExit,
                      onMenu: _toggleMenu,
                      trailing:
                          width != null &&
                              height != null &&
                              width > 0 &&
                              height > 0
                          ? Text(
                              '$width × $height',
                              style: TextStyle(
                                color: Theme.of(
                                  context,
                                ).colorScheme.onSurfaceVariant,
                              ),
                            )
                          : null,
                    ),
                  ),
                ),
                Positioned(
                  left: 0,
                  bottom: 0,
                  right: videoInset,
                  child: _bar(
                    visible: showBars,
                    PlayerBottomBar(
                      player: player,
                      live: live,
                      canSwitch: canSwitch,
                      fullscreen: _fullscreen,
                      fill: fill,
                      onPrevious: () => adjacent(-1),
                      onNext: () => adjacent(1),
                      onFullscreen: _toggleFullscreen,
                      onFill: toggleZoom,
                      onMute: _toggleMute,
                      record: record,
                    ),
                  ),
                ),
                if (_message != null)
                  Positioned(
                    left: 16,
                    top: showBars ? 76 : 16,
                    child: IgnorePointer(child: PlayerMessage(_message!)),
                  ),
                if (_menuOpen)
                  Positioned(
                    top: 0,
                    bottom: 0,
                    right: 0,
                    width: menuWidth,
                    child: FocusScope(
                      node: _menuScope,
                      child: PlayerMenu(
                        controller: _tabs,
                        channel: channel,
                        listed: _listed,
                        programmes: _programmes.$2,
                        feeds: _feeds,
                        feed: feed,
                        loadStreamInfo: _streamInfo,
                        cacheSecs: _cacheSecs,
                        demuxerMaxMb: _demuxerMaxMb,
                        onCacheSecs: (value) => _setBuffer(seconds: value),
                        onDemuxerMaxMb: (value) => _setBuffer(mebibytes: value),
                        onFeed: _chooseFeed,
                        channels: _siblings,
                        loadFavorites: _favorites,
                        onChannel: (c, list) =>
                            _changeChannel(c, siblings: list),
                        onPrevious: () => adjacent(-1),
                        onNext: () => adjacent(1),
                        onLast: _previous == null ? null : _lastChannel,
                        audio: [
                          for (final t in tracks.audio)
                            TrackChoice(
                              t.id,
                              _trackLabel(t.id, t.title, t.language),
                            ),
                        ],
                        audioSelected: player.state.track.audio.id,
                        onAudio: (id) {
                          final track = tracks.audio
                              .where((t) => t.id == id)
                              .firstOrNull;
                          if (track != null) player.setAudioTrack(track);
                        },
                        subtitles: [
                          for (final t in tracks.subtitle)
                            TrackChoice(
                              t.id,
                              _trackLabel(t.id, t.title, t.language),
                            ),
                        ],
                        subtitleSelected: player.state.track.subtitle.id,
                        onSubtitle: (id) {
                          final track = tracks.subtitle
                              .where((t) => t.id == id)
                              .firstOrNull;
                          if (track != null) player.setSubtitleTrack(track);
                        },
                        loadInfo: _info,
                        record: record,
                        onClose: _toggleMenu,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
