import 'package:brentv/models/settings.dart';
import 'package:brentv/playback/mpv/options.dart';

/// libmpv inside brenTV starts with `config=no`, so mpv.conf is not read and
/// these settings are applied as properties instead.
Map<String, String> embeddedMpvProperties(Settings settings) => {
  'cache': 'yes',
  // media_kit turns on a disk cache; live TV would keep writing to it.
  'cache-on-disk': 'no',
  'cache-secs': '${settings.cacheSecs}',
  'demuxer-readahead-secs': '${settings.cacheSecs}',
  'demuxer-max-bytes': '${settings.demuxerMaxMb}MiB',
  // media_kit's 5 s gives up on providers that are slow to send the first
  // bytes; the reconnect budget handles streams that really stop.
  'network-timeout': '20',
  // brenTV draws its own controls and messages.
  'osd-level': '0',
  ...extraMpvProperties(settings.mpvExtraArgs),
};

/// The hwdec value for the embedded player. An empty setting means "from
/// mpv.conf", which the embedded player doesn't read.
String embeddedHwdec(Settings settings) =>
    settings.hwdec.isEmpty ? 'auto-safe' : settings.hwdec;

/// Options that would break rendering inside the app or that only make
/// sense for a separate mpv window.
const _windowOnly = {
  'vo',
  'gpu-context',
  'gpu-api',
  'wid',
  'input-ipc-server',
  'idle',
  'force-window',
  'config',
  'config-dir',
  'osc',
  'border',
  'geometry',
  'autofit',
  'autofit-larger',
  'autofit-smaller',
  'fs',
  'fullscreen',
  'ontop',
  'title',
  'terminal',
  'input-default-bindings',
  'input-vo-keyboard',
  'player-operation-mode',
};

/// `--key=value`, `--key` and `--no-key` from the Extra mpv arguments
/// setting, as properties. Invalid text and window options are skipped.
Map<String, String> extraMpvProperties(String text) {
  final List<String> args;
  try {
    args = splitMpvArgs(text);
  } on FormatException {
    return const {};
  }
  final properties = <String, String>{};
  for (final arg in args) {
    if (!arg.startsWith('--') || arg.length < 3) continue;
    final body = arg.substring(2);
    final equals = body.indexOf('=');
    var key = equals < 0 ? body : body.substring(0, equals);
    var value = equals < 0 ? 'yes' : body.substring(equals + 1);
    if (equals < 0 && key.startsWith('no-')) {
      key = key.substring(3);
      value = 'no';
    }
    if (key.isEmpty || _windowOnly.contains(key)) continue;
    properties[key] = value;
  }
  return properties;
}

/// The options mpv's built-in `low-latency` profile changes. They are saved
/// before the profile is applied so they can be restored for movies. Its
/// demuxer options are restored as a list so existing FFmpeg flags survive.
const lowLatencyOptions = [
  'audio-buffer',
  'vd-lavc-threads',
  'cache-pause',
  'demuxer-lavf-o',
  'demuxer-lavf-probe-info',
  'demuxer-lavf-analyzeduration',
  'video-sync',
  'interpolation',
  'video-latency-hacks',
  'stream-buffer-size',
];
