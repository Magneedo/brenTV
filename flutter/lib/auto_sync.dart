import 'dart:async';
import 'dart:ui' show AppExitResponse;

import 'package:flutter/widgets.dart';
import 'package:protobuf/protobuf.dart' show GeneratedMessageGenericExtensions;

import 'generated/generated_proto.pb.dart' as pb;
import 'native_bridge.dart';

/// Runs automatic sync once it is set up: at startup, when the app returns
/// to the foreground or goes to the background, shortly after favorites,
/// History or a stopped movie change, and before quitting with changes not
/// yet synced. One run at a time; the result is in [status].
class AutoSyncRunner with WidgetsBindingObserver {
  AutoSyncRunner._();
  static final instance = AutoSyncRunner._();

  // A focus change on desktop also reports "resumed".
  static const _resumeGap = Duration(minutes: 2);
  static const _exitWait = Duration(seconds: 5);

  final status = ValueNotifier<pb.AutoSync>(pb.AutoSync());
  bool get enabled => status.value.server.isNotEmpty;

  Timer? _timer;
  Future<void>? _running;
  bool _again = false;
  bool _pending = false;
  bool _started = false;
  DateTime? _lastRun;

  Future<void> start() async {
    if (_started) return;
    _started = true;
    WidgetsBinding.instance.addObserver(this);
    NativeBridge.instance.onActivity = _changed;
    try {
      status.value = await NativeBridge.instance.autoSyncSetup(pb.AutoSync());
    } catch (_) {
      return;
    }
    if (enabled) unawaited(runNow());
  }

  void _changed(Duration settle) {
    if (!enabled) return;
    _pending = true;
    _timer?.cancel();
    _timer = Timer(settle, () => unawaited(runNow()));
  }

  /// Syncs now, or once more after the run in progress.
  Future<void> runNow() {
    _timer?.cancel();
    final running = _running;
    if (running != null) {
      _again = true;
      return running;
    }
    return _running = _run();
  }

  Future<void> _run() async {
    try {
      do {
        _again = false;
        final changes = _pending;
        _pending = false;
        _lastRun = DateTime.now();
        try {
          status.value = await NativeBridge.instance.autoSyncRun();
        } catch (_) {
          // A failed native call must not leave a stale success on screen.
          final failure = status.value.deepCopy()
            ..error = 'Could not sync. Check the library and try again.';
          status.value = failure;
        }
        // Local changes that didn't reach the server are retried on quit.
        if (changes && status.value.hasError()) _pending = true;
      } while (_again && enabled);
    } finally {
      _running = null;
    }
  }

  /// Saves a new setup (an empty server turns sync off) and syncs once.
  Future<pb.AutoSync> setup(pb.AutoSync request) async {
    _timer?.cancel();
    await _running;
    status.value = await NativeBridge.instance.autoSyncSetup(
      request..update = true,
    );
    if (enabled) {
      await runNow();
    } else {
      _pending = false;
      _again = false;
      _timer?.cancel();
    }
    return status.value;
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (!enabled) return;
    final last = _lastRun;
    if (state == AppLifecycleState.paused ||
        (state == AppLifecycleState.resumed &&
            (last == null || DateTime.now().difference(last) > _resumeGap))) {
      unawaited(runNow());
    }
  }

  @override
  Future<AppExitResponse> didRequestAppExit() async {
    final wait = enabled && _pending ? runNow() : _running;
    if (wait != null) await wait.timeout(_exitWait, onTimeout: () {});
    return AppExitResponse.exit;
  }
}
