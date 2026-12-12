import 'dart:convert';
import 'dart:io';

import 'package:brentv/auto_sync.dart';
import 'package:brentv/generated/generated_proto.pb.dart' as pb;
import 'package:brentv/native_bridge.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'Automatic sync uploads only an encrypted copy and follows local changes',
    () async {
      final dir = await Directory.systemTemp.createTemp('brentv-autosync-');
      final bridge = NativeBridge.instance;
      final copies = <String, List<int>>{};
      final requests = <String>[];
      int? fail;
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      server.listen((request) async {
        final body = await request.fold<List<int>>([], (a, b) => a..addAll(b));
        requests.add('${request.method} ${request.uri.path}');
        final response = request.response;
        if (fail != null) {
          response.statusCode = fail;
        } else if (request.method == 'PUT') {
          copies[request.uri.path] = body;
          response.statusCode = 201;
        } else if (copies[request.uri.path] case final copy?) {
          response.add(copy);
        } else {
          response.statusCode = 404;
        }
        await response.close();
      });
      addTearDown(() async {
        await server.close(force: true);
        bridge.dispose();
        await dir.delete(recursive: true);
      });
      await bridge.initialize(
        pb.InitMessage(dbPath: dir.path, tempPath: dir.path),
      );
      Future<String> sql(String query) async {
        final result = await Process.run('sqlite3', [
          '${dir.path}/db_rust.sqlite',
          query,
        ]);
        expect(result.exitCode, 0, reason: result.stderr.toString());
        return result.stdout.toString().trim();
      }

      await sql("""
INSERT INTO sources (id,name,source_type,url,username,password) VALUES
 (1,'Test catalog',2,'https://example.invalid','fixture-user','fixture-private');
INSERT INTO channels(id,name,media_type,ext_key,source_id,favorite,last_watched) VALUES
 (11,'Test film',1,'1:900',1,1,400);
""");
      final runner = AutoSyncRunner.instance;
      await runner.start();
      expect(runner.enabled, isFalse);
      await expectLater(
        runner.setup(pb.AutoSync(server: 'http://example.com/', newCode: true)),
        throwsA(anything),
      );

      final url = 'http://127.0.0.1:${server.port}/tv-sync';
      final on = await runner.setup(pb.AutoSync(server: url, newCode: true));
      expect(on.server, '$url/');
      expect(on.code, matches(RegExp(r'^[0-9]{39}$')));
      expect(on.hasError(), isFalse);
      expect(on.lastSync.toInt(), greaterThan(0));
      expect(requests, hasLength(2));
      final path = requests.last.split(' ').last;
      expect(requests, ['GET $path', 'PUT $path']);
      expect(path, matches(RegExp(r'^/tv-sync/[0-9a-f]{32}$')));
      expect(path, isNot(contains(on.code)));
      final raw = latin1.decode(copies[path]!);
      for (final s in ['fixture', 'example.invalid', 'Test film', on.code]) {
        expect(raw, isNot(contains(s)));
      }

      // Unfavoriting syncs a few seconds later; the copy changes.
      final before = copies[path];
      await bridge.favorite(11, false);
      final deadline = DateTime.now().add(const Duration(seconds: 15));
      while (requests.length < 4 && DateTime.now().isBefore(deadline)) {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      }
      expect(requests.skip(2), ['GET $path', 'PUT $path']);
      expect(copies[path], isNot(before));

      // Nothing new: a run downloads but doesn't upload.
      await runner.runNow();
      expect(requests.skip(4), ['GET $path']);

      fail = 503;
      await runner.runNow();
      expect(runner.status.value.error, 'The sync server answered 503');
      fail = null;

      final off = await runner.setup(pb.AutoSync());
      expect(off.server, isEmpty);
      expect(off.code, isEmpty);
      expect(runner.enabled, isFalse);
      expect(
        await sql(
          "SELECT COUNT(*) FROM settings WHERE key LIKE 'autoSync%' AND value IS NOT NULL;",
        ),
        '0',
      );
    },
    skip: Platform.environment['BRENTV_NATIVE_TESTS'] != '1',
  );
}
