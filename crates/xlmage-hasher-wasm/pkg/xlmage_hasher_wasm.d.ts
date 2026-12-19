/* tslint:disable */
/* eslint-disable */

/**
 * Incremental, single-threaded BLAKE3 hasher exposed to JavaScript/Workers.
 */
export class StreamingBlake3Hasher {
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Returns the lowercase 64-char hex BLAKE3 digest without consuming the hasher state.
     */
    finalize_hex(): string;
    /**
     * Creates a new streaming BLAKE3 hasher initialized to the empty state.
     */
    constructor();
    /**
     * Resets the hasher back to its initial empty state for reuse.
     */
    reset(): void;
    /**
     * Feeds the next chunk of input bytes into the hasher.
     */
    update(chunk: Uint8Array | number[]): void;
}

/**
 * Computes the lowercase 64-char hex BLAKE3 digest for a byte slice in one call.
 */
export function blake3_hex(data: Uint8Array | number[]): string;

/**
 * Returns the crate version string (`CARGO_PKG_VERSION`).
 */
export function version(): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_streamingblake3hasher_free: (a: number, b: number) => void;
    readonly blake3_hex: (a: number, b: number, c: number) => void;
    readonly streamingblake3hasher_finalize_hex: (a: number, b: number) => void;
    readonly streamingblake3hasher_new: () => number;
    readonly streamingblake3hasher_reset: (a: number) => void;
    readonly streamingblake3hasher_update: (a: number, b: number, c: number) => void;
    readonly version: (a: number) => void;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export: (a: number, b: number) => number;
    readonly __wbindgen_export2: (a: number, b: number, c: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
