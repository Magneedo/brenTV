import 'dart:io';
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'auto_sync.dart';
import 'generated/generated_proto.pb.dart' as pb;
import 'native_bridge.dart';

String _grouped(String number) =>
    RegExp(r'.{3}').allMatches(number).map((m) => m[0]).join(' ');

class PrivateSync extends StatefulWidget {
  const PrivateSync({super.key});
  @override
  State<PrivateSync> createState() => _PrivateSyncState();
}

class _PrivateSyncState extends State<PrivateSync> {
  bool _busy = false;
  String? _status;

  Future<void> _run(Future<void> Function() action) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _status = null;
    });
    try {
      await action();
    } catch (_) {
      _status =
          'Could not sync. Check the file, sync number and available space.';
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _export() async {
    final result = await NativeBridge.instance.syncFile(pb.SyncFile());
    if (!mounted) return;
    if (result.total == 0) {
      _status = 'No favorites, history or movie positions to share yet.';
      return;
    }
    final path = await FilePicker.platform.saveFile(
      dialogTitle: 'Save encrypted sync file',
      fileName: 'brentv-${DateTime.now().millisecondsSinceEpoch}.brensync',
      bytes: Uint8List.fromList(result.payload),
    );
    if (path == null || !mounted) return;
    final number = _grouped(result.code);
    await showDialog<void>(
      context: context,
      barrierDismissible: false,
      builder: (context) => PopScope(
        canPop: false,
        child: AlertDialog(
          title: const Text('Save your sync number'),
          scrollable: true,
          content: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text(
                'This number unlocks the file you just saved. Keep it separate from the file. Anyone with both can read your activity.',
              ),
              const SizedBox(height: 16),
              SelectableText(
                number,
                style: Theme.of(context).textTheme.titleLarge,
              ),
              const SizedBox(height: 16),
              const Text(
                'It only appears here. If you lose it, export a new file.',
              ),
            ],
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('Done'),
            ),
          ],
        ),
      ),
    );
    _status = 'Saved an encrypted file with ${result.total} items.';
  }

  Future<void> _import() async {
    final picked = await FilePicker.platform.pickFiles(
      dialogTitle: 'Open a brenTV sync file',
      type: FileType.any,
      withData: false,
    );
    if (picked == null || !mounted) return;
    final path = picked.files.single.path;
    if (path == null) throw const FormatException();
    final file = File(path);
    const max = 8 * 1024 * 1024;
    if (await file.length() > max) throw const FormatException();
    final data = await file
        .openRead(0, max + 1)
        .fold<BytesBuilder>(BytesBuilder(), (out, chunk) => out..add(chunk));
    if (data.length == 0 || data.length > max) throw const FormatException();
    if (!mounted) return;
    final code = await showDialog<String>(
      context: context,
      builder: (context) => const _NumberDialog(action: 'Preview'),
    );
    if (code == null || !mounted) return;
    final request = pb.SyncFile(payload: data.takeBytes(), code: code);
    final check = await NativeBridge.instance.syncFile(request);
    if (!mounted) return;
    if (check.matched == 0) {
      _status = 'No matching items. Add or refresh the same sources first.';
      return;
    }
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Merge activity?'),
        scrollable: true,
        content: Text(
          '${check.matched} of ${check.total} items match this device. '
          'For each favorite and history item, the most recent change on either device wins, removals included. '
          'History keeps the 36 most recent items. For movies, the latest saved position wins, even if you rewound.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Merge'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    request.apply = true;
    final done = await NativeBridge.instance.syncFile(request);
    _status = 'Merged ${done.matched} matching items.';
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(title: const Text('Private sync')),
    body: ListView(
      padding: const EdgeInsets.all(20),
      children: [
        const _AutoSyncSection(),
        const Divider(height: 48),
        Text('Sync with a file', style: Theme.of(context).textTheme.titleLarge),
        const SizedBox(height: 12),
        const Text(
          'Save an encrypted file on this device. Move it to your other device, then open it there with the separate sync number. Repeat when you want to sync again.',
        ),
        const SizedBox(height: 16),
        const Text(
          'Only matching favorites, categories, history and movie positions are merged. Sources, passwords and media stay on the device. No account or server is involved.',
        ),
        const SizedBox(height: 24),
        FilledButton.icon(
          icon: const Icon(Icons.lock_outline),
          label: const Text('Save encrypted file'),
          onPressed: _busy ? null : () => _run(_export),
        ),
        const SizedBox(height: 12),
        OutlinedButton.icon(
          icon: const Icon(Icons.folder_open),
          label: const Text('Open sync file'),
          onPressed: _busy ? null : () => _run(_import),
        ),
        const SizedBox(height: 16),
        if (_busy) const LinearProgressIndicator(),
        if (_status != null) Semantics(liveRegion: true, child: Text(_status!)),
      ],
    ),
  );
}

class _NumberDialog extends StatefulWidget {
  const _NumberDialog({required this.action});
  final String action;
  @override
  State<_NumberDialog> createState() => _NumberDialogState();
}

class _NumberDialogState extends State<_NumberDialog> {
  String _number = '';
  bool _hidden = true;
  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Enter sync number'),
    scrollable: true,
    content: TextField(
      autofocus: true,
      obscureText: _hidden,
      enableSuggestions: false,
      autocorrect: false,
      maxLength: 39,
      keyboardType: TextInputType.number,
      enableIMEPersonalizedLearning: false,
      inputFormatters: [FilteringTextInputFormatter.digitsOnly],
      decoration: InputDecoration(
        labelText: '39-digit number',
        suffixIcon: IconButton(
          tooltip: _hidden ? 'Show number' : 'Hide number',
          icon: Icon(_hidden ? Icons.visibility : Icons.visibility_off),
          onPressed: () => setState(() => _hidden = !_hidden),
        ),
      ),
      onChanged: (value) => setState(() => _number = value),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Cancel'),
      ),
      FilledButton(
        onPressed: _number.length == 39
            ? () => Navigator.pop(context, _number)
            : null,
        child: Text(widget.action),
      ),
    ],
  );
}

class _AutoSyncSection extends StatefulWidget {
  const _AutoSyncSection();
  @override
  State<_AutoSyncSection> createState() => _AutoSyncSectionState();
}

class _AutoSyncSectionState extends State<_AutoSyncSection> {
  final _server = TextEditingController();
  bool _busy = false;
  bool _shown = false;
  String? _problem;

  @override
  void dispose() {
    _server.dispose();
    super.dispose();
  }

  Future<void> _apply(pb.AutoSync request) async {
    setState(() {
      _busy = true;
      _problem = null;
    });
    try {
      await AutoSyncRunner.instance.setup(request);
    } catch (_) {
      _problem = request.server.isEmpty
          ? 'Could not turn off automatic sync.'
          : 'Enter a full https:// address and a 39-digit sync number.';
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _create() async {
    await _apply(pb.AutoSync(server: _server.text, newCode: true));
    final code = AutoSyncRunner.instance.status.value.code;
    if (!mounted || code.isEmpty) return;
    await showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Your sync number'),
        scrollable: true,
        content: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text(
              'Enter this number and the same server address on your other devices. Keep it private. Anyone with both can read and change your synced activity.',
            ),
            const SizedBox(height: 16),
            SelectableText(
              _grouped(code),
              style: Theme.of(context).textTheme.titleLarge,
            ),
            const SizedBox(height: 16),
            const Text('You can show it again on this page.'),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Done'),
          ),
        ],
      ),
    );
  }

  Future<void> _join() async {
    final code = await showDialog<String>(
      context: context,
      builder: (context) => const _NumberDialog(action: 'Use'),
    );
    if (code == null || !mounted) return;
    await _apply(pb.AutoSync(server: _server.text, code: code));
  }

  Future<void> _turnOff() async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Turn off automatic sync?'),
        content: const Text(
          'This device forgets the sync number and stops syncing. Your activity here stays. Other devices keep syncing, and the server keeps its encrypted copy.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Turn off'),
          ),
        ],
      ),
    );
    if (confirmed == true) {
      _shown = false;
      await _apply(pb.AutoSync());
    }
  }

  Future<void> _syncNow() async {
    setState(() => _busy = true);
    try {
      await AutoSyncRunner.instance.runNow();
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  String _when(BuildContext context, int seconds) {
    final at = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
    final now = DateTime.now();
    final time = TimeOfDay.fromDateTime(at).format(context);
    if (at.year == now.year && at.month == now.month && at.day == now.day) {
      return 'Last synced at $time.';
    }
    final day = MaterialLocalizations.of(context).formatMediumDate(at);
    return 'Last synced $day at $time.';
  }

  @override
  Widget build(BuildContext context) => ValueListenableBuilder<pb.AutoSync>(
    valueListenable: AutoSyncRunner.instance.status,
    builder: (context, status, _) {
      final on = status.server.isNotEmpty;
      final ready = !_busy && _server.text.trim().isNotEmpty;
      final theme = Theme.of(context);
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text('Automatic sync', style: theme.textTheme.titleLarge),
          const SizedBox(height: 12),
          const Text(
            'Use the same server and sync number on each device. Your favorites, history and movie positions are encrypted before upload. The server can see your IP address, timing and file size. No account is needed.',
          ),
          const SizedBox(height: 16),
          if (!on) ...[
            TextField(
              controller: _server,
              onChanged: (_) => setState(() {}),
              enabled: !_busy,
              keyboardType: TextInputType.url,
              autocorrect: false,
              enableSuggestions: false,
              decoration: const InputDecoration(
                labelText: 'Server address',
                hintText: 'https://example.com/tv-sync/',
              ),
            ),
            const SizedBox(height: 16),
            FilledButton.icon(
              icon: const Icon(Icons.add),
              label: const Text('Create a sync number'),
              onPressed: ready ? _create : null,
            ),
            const SizedBox(height: 12),
            OutlinedButton.icon(
              icon: const Icon(Icons.pin_outlined),
              label: const Text('Use an existing number'),
              onPressed: ready ? _join : null,
            ),
          ] else ...[
            Text('Server: ${status.server}'),
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: SelectableText(
                    _shown ? _grouped(status.code) : 'Sync number hidden',
                  ),
                ),
                IconButton(
                  tooltip: _shown ? 'Hide number' : 'Show number',
                  icon: Icon(_shown ? Icons.visibility_off : Icons.visibility),
                  onPressed: () => setState(() => _shown = !_shown),
                ),
                IconButton(
                  tooltip: 'Copy number',
                  icon: const Icon(Icons.copy),
                  onPressed: () =>
                      Clipboard.setData(ClipboardData(text: status.code)),
                ),
              ],
            ),
            const SizedBox(height: 8),
            Semantics(
              liveRegion: true,
              child: Text(
                status.hasError()
                    ? status.error
                    : status.lastSync > 0
                    ? _when(context, status.lastSync.toInt())
                    : 'Not synced yet.',
                style: status.hasError()
                    ? TextStyle(color: theme.colorScheme.error)
                    : null,
              ),
            ),
            const SizedBox(height: 16),
            FilledButton.icon(
              icon: const Icon(Icons.sync),
              label: const Text('Sync now'),
              onPressed: _busy ? null : _syncNow,
            ),
            const SizedBox(height: 12),
            OutlinedButton.icon(
              icon: const Icon(Icons.sync_disabled),
              label: const Text('Turn off'),
              onPressed: _busy ? null : _turnOff,
            ),
          ],
          if (_busy) ...[
            const SizedBox(height: 16),
            const LinearProgressIndicator(),
          ],
          if (_problem != null) ...[
            const SizedBox(height: 16),
            Semantics(liveRegion: true, child: Text(_problem!)),
          ],
        ],
      );
    },
  );
}
