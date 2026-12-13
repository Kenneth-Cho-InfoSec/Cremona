#!/usr/bin/env python3
"""Custom wasmtime host providing `wasi::thread-spawn` (S16).

The wasmtime CLI provides no thread-spawn host, so
wasm32-wasip1-threads modules fail to instantiate under it. This
host shares one imported shared memory across instances and runs
each spawned thread as a fresh instance calling the module's
`wasi_thread_start(tid, tid)` export on a Python thread.

Usage: wasm_thread_host.py <module.wasm>   (prints THREAD-HOST OK)
Requires the python `wasmtime` package (pip install wasmtime, or
PYTHONPATH pointing at a pip --target install).
"""
import sys, threading

from wasmtime import (
    Config, Engine, FuncType, Limits, Linker, MemoryType, Module,
    SharedMemory, Store, ValType, WasiConfig,
)

def _fixed_as_extern(self):
    # python bindings 51.0.0 bug: SharedMemory._as_extern double-wraps
    # the pointer (ctypes.pointer on an already-pointer value).
    from wasmtime import _ffi as ffi
    union = ffi.wasmtime_extern_union(sharedmemory=self.ptr())
    return ffi.wasmtime_extern_t(ffi.WASMTIME_EXTERN_SHAREDMEMORY, union)

SharedMemory._as_extern = _fixed_as_extern

def main() -> int:
    path = sys.argv[1]
    cfg = Config()
    cfg.wasm_threads = True
    cfg.shared_memory = True
    engine = Engine(cfg)
    module = Module.from_file(engine, path)
    limits = None
    for imp in module.imports:
        if imp.module == "env" and imp.name == "memory":
            limits = imp.type.limits
    if limits is None:
        print("host: module has no env.memory import (link with "
              "--import-memory --shared-memory --export-memory)")
        return 1
    linker = Linker(engine)
    linker.define_wasi()

    def mkwasi():
        wc = WasiConfig()
        wc.inherit_stdout()
        wc.inherit_stderr()
        return wc

    shared = SharedMemory(engine, MemoryType(limits, shared=True))
    store_main = Store(engine)
    store_main.set_wasi(mkwasi())
    linker.define(store_main, "env", "memory", shared)
    errors = []

    def run_thread(tid):
        try:
            st = Store(engine)
            st.set_wasi(mkwasi())
            inst = linker.instantiate(st, module)
            inst.exports(st)["wasi_thread_start"](st, tid, tid)
        except BaseException as e:  # noqa: BLE001 - reported below
            errors.append(repr(e))
            print("host: thread error:", repr(e), flush=True)

    def spawn(tid):
        threading.Thread(target=run_thread, args=(tid,), daemon=True).start()
        return tid

    linker.define_func(
        "wasi", "thread-spawn",
        FuncType([ValType.i32()], [ValType.i32()]), spawn)
    inst = linker.instantiate(store_main, module)
    inst.exports(store_main)["_start"](store_main)
    if errors:
        print("THREAD-HOST ERRORS", errors)
        return 1
    print("THREAD-HOST OK")
    return 0

if __name__ == "__main__":
    sys.exit(main())
