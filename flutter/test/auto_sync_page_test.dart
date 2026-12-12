import 'dart:io';

import 'package:brentv/auto_sync.dart';
import 'package:brentv/generated/generated_proto.pb.dart' as pb;
import 'package:brentv/home.dart';
import 'package:brentv/models/filters.dart';
import 'package:brentv/models/home_manager.dart';
import 'package:brentv/models/view_type.dart';
import 'package:brentv/native_bridge.dart';
import 'package:brentv/private_sync.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets(
    'Private sync page sets up, shows and turns off automatic sync',
    (tester) async {
      late final NativeBridge bridge;
      late final Directory dir;
      late final HttpServer server;
      final copies = <String, List<int>>{};
      await tester.runAsync(() async {
        // Bind the position-write queue to the same real clock as the FFI calls.
        bridge = NativeBridge.instance;
        dir = await Directory.systemTemp.createTemp('brentv-autosync-ui-');
        server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
        server.listen((request) async {
          final body = await request.fold<List<int>>(
            [],
            (a, b) => a..addAll(b),
          );
          final response = request.response;
          if (request.method == 'PUT') {
            copies[request.uri.path] = body;
            response.statusCode = 201;
          } else if (copies[request.uri.path] case final copy?) {
            response.add(copy);
          } else {
            response.statusCode = 404;
          }
          await response.close();
        });
        await bridge.initialize(
          pb.InitMessage(dbPath: dir.path, tempPath: dir.path),
        );
        await AutoSyncRunner.instance.start();
      });
      addTearDown(() async {
        await server.close(force: true);
        bridge.dispose();
        await dir.delete(recursive: true);
      });
      // Lets native replies and loopback requests complete between frames.
      Future<void> settle() async {
        for (var i = 0; i < 20; i++) {
          await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 100)),
          );
          await tester.pump();
        }
      }

      await tester.pumpWidget(const MaterialApp(home: PrivateSync()));
      expect(find.text('Automatic sync'), findsOneWidget);
      expect(find.text('Sync with a file'), findsOneWidget);
      void expectSetupButtons(bool enabled) {
        for (final label in [
          'Create a sync number',
          'Use an existing number',
        ]) {
          final button = tester.widget<ButtonStyleButton>(
            find.ancestor(
              of: find.text(label),
              matching: find.byWidgetPredicate((w) => w is ButtonStyleButton),
            ),
          );
          expect(button.enabled, enabled, reason: label);
        }
      }

      expectSetupButtons(false);
      await tester.enterText(find.byType(TextField), '   ');
      await tester.pump();
      expectSetupButtons(false);

      await tester.enterText(
        find.byType(TextField),
        'http://127.0.0.1:${server.port}/tv-sync',
      );
      await tester.pump();
      expectSetupButtons(true);
      await tester.tap(find.text('Create a sync number'));
      await settle();
      expect(find.text('Your sync number'), findsOneWidget);
      final code = AutoSyncRunner.instance.status.value.code;
      expect(code, matches(RegExp(r'^[0-9]{39}$')));
      final grouped = RegExp(
        r'.{3}',
      ).allMatches(code).map((m) => m[0]).join(' ');
      expect(find.text(grouped), findsOneWidget);
      expect(copies, hasLength(1));
      await tester.tap(find.text('Done'));
      await settle();

      expect(find.text('Sync number hidden'), findsOneWidget);
      expect(find.textContaining('Last synced at'), findsOneWidget);
      expect(find.text(grouped), findsNothing);
      await tester.tap(find.byTooltip('Show number'));
      await tester.pump();
      expect(find.text(grouped), findsOneWidget);

      await tester.tap(find.text('Turn off'));
      await tester.pumpAndSettle();
      expect(find.text('Turn off automatic sync?'), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, 'Turn off'));
      await settle();
      expect(find.text('Create a sync number'), findsOneWidget);
      expect(AutoSyncRunner.instance.enabled, isFalse);

      // A completed merge must update a list that is already on screen.
      late pb.SyncFile saved;
      await tester.runAsync(() async {
        final result = await Process.run('sqlite3', [
          '${dir.path}/db_rust.sqlite',
          """
INSERT INTO sources(id,name,source_type,enabled) VALUES(1,'Test',0,1);
INSERT INTO channels(id,name,media_type,source_id,url,ext_key,favorite,last_watched)
VALUES(1,'Synced channel',0,1,'fixture://live','0:1',1,123);
""",
        ]);
        expect(result.exitCode, 0);
        saved = await bridge
            .syncFile(pb.SyncFile())
            .timeout(const Duration(seconds: 5));
        final reset = await Process.run('sqlite3', [
          '${dir.path}/db_rust.sqlite',
          'UPDATE channels SET favorite=0,last_watched=NULL;',
        ]);
        expect(reset.exitCode, 0);
      });
      await tester.pumpWidget(
        MaterialApp(
          home: Home(
            home: HomeManager(filters: Filters(viewType: ViewType.history)),
          ),
        ),
      );
      await settle();
      expect(find.text('Synced channel'), findsNothing);
      await tester.runAsync(
        () => bridge.syncFile(
          pb.SyncFile(apply: true, payload: saved.payload, code: saved.code),
        ),
      );
      await settle();
      expect(find.text('Synced channel'), findsOneWidget);
      // Refresh an already paged grid without dropping back to the first page.
      await tester.runAsync(() async {
        final result = await Process.run('sqlite3', [
          '${dir.path}/db_rust.sqlite',
          """
WITH RECURSIVE more(id) AS (VALUES(2) UNION ALL SELECT id+1 FROM more WHERE id<80)
INSERT INTO channels(id,name,media_type,source_id,url,ext_key,favorite)
SELECT id, 'Item '||id, 0, 1, 'fixture://live/'||id, '0:'||id, id FROM more;
UPDATE channels SET favorite=0 WHERE id=1;
""",
        ]);
        expect(result.exitCode, 0);
      });
      final filters = Filters(viewType: ViewType.favorites);
      await tester.pumpWidget(
        MaterialApp(
          home: Home(
            key: const ValueKey('paged'),
            home: HomeManager(filters: filters),
          ),
        ),
      );
      await settle();
      final scroll = PrimaryScrollController.of(
        tester.element(find.byType(CustomScrollView)),
      );
      scroll.jumpTo(scroll.position.maxScrollExtent);
      await settle();
      expect(filters.page, 2);
      scroll.jumpTo(scroll.position.maxScrollExtent - 300);
      await tester.pump();
      final offset = scroll.offset;
      expect(offset, greaterThan(0));
      await tester.runAsync(
        () => bridge.syncFile(
          pb.SyncFile(apply: true, payload: saved.payload, code: saved.code),
        ),
      );
      await settle();
      expect(filters.page, 2);
      expect(scroll.offset, closeTo(offset, 1));
    },
    skip: Platform.environment['BRENTV_NATIVE_TESTS'] != '1',
  );
}
