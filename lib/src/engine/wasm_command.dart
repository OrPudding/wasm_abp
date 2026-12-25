import 'dart:convert';
import 'dart:ffi';
import 'dart:isolate';

import 'package:ffi/ffi.dart';

import '../ffi/bindings.dart';
import 'wasm_engine.dart';

/// A WASI command with instance-local JSON-line input and output.
final class WasmCommand {
  WasmCommand._(this._handle);
  final int _handle;
  bool _closed = false;

  static Future<WasmCommand> start({
    required String module,
    required List<String> arguments,
    Map<String, String> environment = const {},
    Map<String, String> preopens = const {},
    List<String> writable = const [],
  }) async {
    final config = jsonEncode({
      'module': module,
      'args': arguments,
      'env': environment,
      'preopens': preopens,
      'writable': writable,
    });
    final handle = await Isolate.run(() {
      final value = config.toNativeUtf8();
      try {
        final bindings = CoreBindings.instance;
        final handle = bindings.commandStart(value);
        if (handle < 0)
          throw WasmAbpException(
            bindings.readLastError() ?? 'Command startup failed',
          );
        return handle;
      } finally {
        calloc.free(value);
      }
    });
    return WasmCommand._(handle);
  }

  static Future<int> pruneCache({Set<String>? retainedSources}) =>
      Isolate.run(() {
        final pointer = jsonEncode(retainedSources?.toList()).toNativeUtf8();
        try {
          final bindings = CoreBindings.instance;
          final bytes = bindings.cachePrune(pointer);
          if (bytes < 0)
            throw WasmAbpException(
              bindings.readLastError() ?? 'Cache cleanup failed',
            );
          return bytes;
        } finally {
          calloc.free(pointer);
        }
      });
  void send(Object message) {
    if (_closed) throw StateError('Command is closed');
    final value = jsonEncode(message).toNativeUtf8();
    try {
      final bindings = CoreBindings.instance;
      if (bindings.commandSend(_handle, value) < 0) {
        throw WasmAbpException(
          bindings.readLastError() ?? 'Command input failed',
        );
      }
    } finally {
      calloc.free(value);
    }
  }

  List<Map<String, Object?>> poll() {
    if (_closed) return const [];
    final bindings = CoreBindings.instance;
    final value = bindings.commandPoll(_handle);
    if (value == nullptr)
      throw WasmAbpException(
        bindings.readLastError() ?? 'Command output failed',
      );
    try {
      return (jsonDecode(value.toDartString()) as List)
          .map((event) => (event as Map).cast<String, Object?>())
          .toList();
    } finally {
      bindings.freeString(value);
    }
  }

  Future<void>? _closing;
  Future<void> close() => _closing ??= _close();

  Future<void> _close() async {
    if (_closed) return;
    _closed = true;
    final handle = _handle;
    await Isolate.run(() {
      final bindings = CoreBindings.instance;
      if (bindings.commandStop(handle) < 0)
        throw WasmAbpException(
          bindings.readLastError() ?? 'Command stop failed',
        );
    });
  }
}
