// An AudioWorkletGlobalScope has no TextDecoder or TextEncoder, which the
// wasm-bindgen glue creates when it loads (for error messages). UTF-8 only,
// and only where they are missing.
if (typeof globalThis.TextDecoder === 'undefined') {
    globalThis.TextDecoder = class {
        decode(bytes) {
            if (!bytes) return '';
            let s = '';
            for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
            try { return decodeURIComponent(escape(s)); } catch { return s; }
        }
    };
}
if (typeof globalThis.TextEncoder === 'undefined') {
    globalThis.TextEncoder = class {
        encode(str = '') {
            const s = unescape(encodeURIComponent(str));
            const out = new Uint8Array(s.length);
            for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
            return out;
        }
        encodeInto(str, view) {
            const b = this.encode(str);
            view.set(b.subarray(0, view.length));
            return { read: str.length, written: Math.min(b.length, view.length) };
        }
    };
}
