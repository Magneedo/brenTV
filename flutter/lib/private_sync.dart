import 'dart:io';
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'generated/generated_proto.pb.dart' as pb;
import 'native_bridge.dart';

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
    final number = RegExp(
      r'.{3}',
    ).allMatches(result.code).map((m) => m[0]).join(' ');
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
      builder: (context) => const _NumberDialog(),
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
          'This adds favorites, keeps the 36 most recent history items and imports movie positions when missing or watched more recently. '
          'Favorites removed elsewhere can return.',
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
        Text(
          'Move activity between devices',
          style: Theme.of(context).textTheme.titleLarge,
        ),
        const SizedBox(height: 12),
        const Text(
          'Save an encrypted file on this device. Move it to your other device, then open it there with the separate sync number. Repeat when you want to sync again.',
        ),
        const SizedBox(height: 16),
        const Text(
          'Only matching favorites, categories, history and movie positions are merged. Sources, passwords and media stay on the device. No brenTV account or server is involved.',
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
  const _NumberDialog();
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
        child: const Text('Preview'),
      ),
    ],
  );
}
