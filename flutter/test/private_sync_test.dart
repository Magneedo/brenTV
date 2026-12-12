import 'dart:convert';
import 'dart:io';

import 'package:brentv/generated/generated_proto.pb.dart' as pb;
import 'package:brentv/models/channel.dart';
import 'package:brentv/models/media_type.dart';
import 'package:brentv/native_bridge.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'Private sync authenticates before merging across catalog IDs',
    () async {
      final dir = await Directory.systemTemp.createTemp('brentv-sync-');
      final bridge = NativeBridge.instance;
      addTearDown(() async {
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
INSERT INTO channels(id,name,media_type,ext_key,source_id,favorite,last_watched,series_id) VALUES
 (11,'Test film',1,'1:900',1,1,400,NULL),
 (12,'Test episode',1,'episode:1:2',1,2,300,1),
 (13,'Live',0,'0:800',1,0,200,NULL);
INSERT INTO groups(id,name,source_id,media_type,favorite) VALUES(5,'Movies',1,1,1);
""");
      final film = Channel(
        id: 11,
        name: 'Test film',
        sourceId: 1,
        mediaType: MediaType.movie,
        favorite: true,
      );
      bridge.checkpointMovie(film, 1800);
      expect(await bridge.getMoviePosition(11), 1800);
      bridge.checkpointMovie(film, 1805);
      expect(await bridge.getMoviePosition(11), 1800);
      bridge.checkpointMovie(film, 1845);
      await bridge.setMoviePosition(11, 1800);
      expect(await bridge.getMoviePosition(11), 1800);
      await bridge.setMoviePosition(12, 721);
      final saved = await bridge.syncFile(pb.SyncFile());
      expect(saved.total, 4);
      expect(saved.code, matches(RegExp(r'^[0-9]{39}$')));
      final other = await bridge.syncFile(pb.SyncFile());
      expect(other.code, isNot(saved.code));
      expect(other.payload, isNot(saved.payload));
      final raw = latin1.decode(saved.payload);
      for (final s in [
        'fixture-user',
        'fixture-private',
        'example.invalid',
        'Test film',
        saved.code,
      ]) {
        expect(raw, isNot(contains(s)));
      }
      await sql("UPDATE channels SET last_watched=4102444800 WHERE id=11;");
      final skew = await bridge.syncFile(pb.SyncFile());
      final preview = await bridge.syncFile(
        pb.SyncFile(payload: skew.payload, code: skew.code),
      );
      expect(preview.matched, 4);
      // A different catalog layout, including an episode with no stream_id.
      await sql("""
DELETE FROM movie_positions;
UPDATE channels SET id=id+100, favorite=0,last_watched=NULL;
UPDATE groups SET id=50, favorite=0;
UPDATE channels SET last_watched=500 WHERE id=112;
INSERT INTO movie_positions(channel_id,position) VALUES(112,120);
""");
      Future<pb.SyncFile> load({
        List<int>? bytes,
        String? code,
        bool apply = false,
      }) => bridge.syncFile(
        pb.SyncFile(
          payload: bytes ?? saved.payload,
          code: code ?? saved.code,
          apply: apply,
        ),
      );
      await expectLater(load(code: other.code, apply: true), throwsA(anything));
      final broken = saved.payload.toList();
      broken[broken.length - 1] ^= 1;
      await expectLater(load(bytes: broken, apply: true), throwsA(anything));
      expect((await load()).matched, 4);
      expect(await sql('SELECT SUM(favorite) FROM channels;'), '0');
      expect(await bridge.getMoviePosition(111), isNull);
      await bridge.syncFile(
        pb.SyncFile(payload: skew.payload, code: skew.code, apply: true),
      );
      expect(await bridge.getMoviePosition(111), 1800);
      expect(
        await sql(
          'SELECT favorite,last_watched IS NULL FROM channels WHERE id=111;',
        ),
        '1|1',
      );
      expect((await load(apply: true)).matched, 4);
      expect(await bridge.getMoviePosition(111), 1800);
      expect(await bridge.getMoviePosition(112), 120);
      expect(await sql('SELECT favorite FROM groups WHERE id=50;'), '1');
      expect(
        await sql('SELECT last_watched FROM channels WHERE id=113;'),
        '200',
      );
      await load(apply: true);
      expect(await sql('SELECT SUM(favorite) FROM channels;'), '3');
      await sql("UPDATE sources SET username='another-user';");
      expect((await load()).matched, 0);
    },
    skip: Platform.environment['BRENTV_NATIVE_TESTS'] != '1',
  );
}
