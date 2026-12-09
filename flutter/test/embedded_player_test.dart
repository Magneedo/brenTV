import 'package:brentv/models/channel.dart';
import 'package:brentv/models/media_type.dart';
import 'package:brentv/models/settings.dart';
import 'package:brentv/playback/embedded/options.dart';
import 'package:brentv/playback/embedded/side_menu.dart';
import 'package:brentv/playback/embedded/texture_size.dart';
import 'package:brentv/playback/feeds.dart';
import 'package:brentv/theme.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

Channel channel(int id, String name, {int quality = 0}) => Channel(
  id: id,
  name: name,
  url: 'http://provider.invalid/live/$id.ts',
  mediaType: MediaType.livestream,
  sourceId: 1,
  favorite: false,
  quality: quality,
);

void main() {
  test('texture follows the fitted picture in physical pixels', () {
    const source = Size(1920, 1080);
    const viewport = Size(900, 600);
    expect(
      fittedTextureSize(source, viewport, fill: false),
      const Size(900, 507),
    );
    expect(
      fittedTextureSize(source, viewport, fill: true),
      const Size(1067, 600),
    );
    expect(
      fittedTextureSize(const Size(1080, 1920), viewport, fill: false),
      const Size(338, 600),
    );
    expect(fittedTextureSize(source, viewport * 2, fill: true), isNull);
    expect(
      fittedTextureSize(source, const Size(3840, 2160), fill: false),
      isNull,
    );
    expect(fittedTextureSize(source, Size.zero, fill: false), isNull);
  });

  test('settings become libmpv properties without disk cache', () {
    final properties = embeddedMpvProperties(
      Settings(cacheSecs: 3, demuxerMaxMb: 64),
    );
    expect(properties['cache'], 'yes');
    expect(properties['cache-on-disk'], 'no');
    expect(properties['cache-secs'], '3');
    expect(properties['demuxer-readahead-secs'], '3');
    expect(properties['demuxer-max-bytes'], '64MiB');
    expect(properties['osd-level'], '0');
  });

  test('empty hwdec means auto-safe in the embedded player', () {
    expect(embeddedHwdec(Settings(hwdec: '')), 'auto-safe');
    expect(embeddedHwdec(Settings(hwdec: 'vaapi')), 'vaapi');
  });

  test('extra mpv arguments become properties, window options are skipped', () {
    expect(
      extraMpvProperties(
        '--profile=fast --no-border --deband --no-audio-display '
        '--vo=gpu --gpu-context=wayland --geometry=50% '
        '--input-ipc-server=/tmp/x --sub-font="Noto Sans" plain',
      ),
      {
        'profile': 'fast',
        'deband': 'yes',
        'audio-display': 'no',
        'sub-font': 'Noto Sans',
      },
    );
    expect(extraMpvProperties("'unclosed"), isEmpty);
    expect(extraMpvProperties(''), isEmpty);
  });

  test('extra arguments override the managed ones', () {
    final properties = embeddedMpvProperties(
      Settings(mpvExtraArgs: '--cache-secs=30'),
    );
    expect(properties['cache-secs'], '30');
  });

  testWidgets(
    'Stream tab shows input rate, applies buffer choices, and switches feeds',
    (tester) async {
      final playing = channel(1, 'Sports HD', quality: 2);
      final alternate = channel(2, 'Sports FHD', quality: 3);
      final current = Feed(playing, playing.url!);
      final feeds = [current, Feed(alternate, alternate.url!, alternate: true)];
      final cacheChanges = <int>[];
      final bufferChanges = <int>[];
      final chosen = <Feed>[];
      final picked = <Channel>[];
      final controller = TabController(
        length: PlayerMenu.tabs.length,
        vsync: const TestVSync(),
      );
      addTearDown(controller.dispose);
      await tester.pumpWidget(
        MaterialApp(
          theme: dwlTheme(showFocusOutline: true),
          home: Scaffold(
            body: Align(
              alignment: Alignment.centerRight,
              child: SizedBox(
                width: playerMenuWidth,
                child: PlayerMenu(
                  controller: controller,
                  channel: playing,
                  listed: playing,
                  programmes: 'Now 20:00 · Match\nNext 22:00 · News',
                  feeds: feeds,
                  feed: current,
                  loadStreamInfo: () async => [
                    ('Input rate', '6.0 Mb/s'),
                    ('Buffered', '2.4 s'),
                  ],
                  cacheSecs: 10,
                  demuxerMaxMb: 150,
                  onCacheSecs: cacheChanges.add,
                  onDemuxerMaxMb: bufferChanges.add,
                  onFeed: chosen.add,
                  channels: [playing, channel(3, 'News'), channel(4, 'Movies')],
                  loadFavorites: () async => [],
                  onChannel: (c, list) => picked.add(c),
                  onPrevious: () {},
                  onNext: () {},
                  onLast: null,
                  audio: const [TrackChoice('auto', 'Auto')],
                  audioSelected: 'auto',
                  onAudio: (_) {},
                  subtitles: const [TrackChoice('no', 'Off')],
                  subtitleSelected: 'no',
                  onSubtitle: (_) {},
                  loadInfo: () async => [('Decoding', 'Hardware (vaapi)')],
                  onClose: () {},
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Stream'), findsOneWidget);
      expect(find.text('Quality'), findsNothing);
      expect(find.text('Auto'), findsNothing);
      expect(find.text('6.0 Mb/s'), findsOneWidget);
      expect(find.text('2.4 s'), findsOneWidget);
      expect(find.textContaining('Now 20:00 · Match'), findsOneWidget);
      expect(
        tester
            .widget<ListTile>(find.widgetWithText(ListTile, 'Sports HD'))
            .selected,
        isTrue,
      );
      await tester.tap(find.text('10 s'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('20 s').last);
      await tester.pumpAndSettle();
      expect(cacheChanges, [20]);
      await tester.tap(find.text('150 MiB'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('256 MiB').last);
      await tester.pumpAndSettle();
      expect(bufferChanges, [256]);
      await tester.tap(find.text('FHD · Sports FHD'));
      expect(chosen.single.channel.id, 2);

      await tester.tap(find.text('Channels'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('News'));
      expect(picked.single.id, 3);

      await tester.tap(find.text('Info'));
      await tester.pumpAndSettle();
      expect(find.text('Hardware (vaapi)'), findsOneWidget);
      // The Info tab refreshes every second until it is closed.
      await tester.pumpWidget(const SizedBox());
    },
  );
}
