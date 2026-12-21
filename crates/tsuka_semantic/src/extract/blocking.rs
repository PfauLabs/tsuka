use tsrs_ast::{self as ast, Kind, Node, Symbol};
use tsrs_core::P;

use super::{Extractor, declared_in_libs, member_or_ident, owner_name};
use crate::facts::BlockingCall;

struct BlockingSpec {
    fn_name: &'static str,
    module: &'static str,
    call_name: &'static str,
    async_alt: &'static str,
}

macro_rules! blocking {
    ($module:literal, $fn_name:literal, $async_alt:literal) => {
        BlockingSpec {
            fn_name: $fn_name,
            module: $module,
            call_name: concat!($module, ".", $fn_name),
            async_alt: $async_alt,
        }
    };
}

const NODE_BLOCKING: &[BlockingSpec] = &[
    // node:fs (heavy I/O; existsSync and cheap statSync/accessSync/realpathSync intentionally omitted)
    blocking!("fs", "readFileSync", "fs/promises.readFile"),
    blocking!("fs", "writeFileSync", "fs/promises.writeFile"),
    blocking!("fs", "appendFileSync", "fs/promises.appendFile"),
    blocking!("fs", "copyFileSync", "fs/promises.copyFile"),
    blocking!("fs", "readdirSync", "fs/promises.readdir"),
    blocking!("fs", "rmSync", "fs/promises.rm"),
    blocking!("fs", "rmdirSync", "fs/promises.rmdir"),
    blocking!("fs", "renameSync", "fs/promises.rename"),
    blocking!("fs", "unlinkSync", "fs/promises.unlink"),
    // node:child_process
    blocking!("child_process", "execSync", "promisify(exec)"),
    blocking!("child_process", "execFileSync", "promisify(execFile)"),
    blocking!("child_process", "spawnSync", "spawn"),
    // node:crypto
    blocking!("crypto", "pbkdf2Sync", "promisify(crypto.pbkdf2)"),
    blocking!("crypto", "scryptSync", "promisify(crypto.scrypt)"),
    blocking!("crypto", "generateKeyPairSync", "promisify(crypto.generateKeyPair)"),
    blocking!("crypto", "generateKeySync", "promisify(crypto.generateKey)"),
    // node:zlib
    blocking!("zlib", "gzipSync", "promisify(zlib.gzip)"),
    blocking!("zlib", "gunzipSync", "promisify(zlib.gunzip)"),
    blocking!("zlib", "deflateSync", "promisify(zlib.deflate)"),
    blocking!("zlib", "inflateSync", "promisify(zlib.inflate)"),
    blocking!("zlib", "brotliCompressSync", "promisify(zlib.brotliCompress)"),
    blocking!("zlib", "brotliDecompressSync", "promisify(zlib.brotliDecompress)"),
];

impl Extractor<'_> {
    pub(super) fn blocking_call(&mut self, call: P<Node>) {
        if self.blocking_owner().is_none() {
            return;
        }
        let Some(target) = call.expression().and_then(member_or_ident).filter(|name| name.kind() == Kind::Identifier)
        else {
            return;
        };
        if !self.has_aliased_import {
            let text = target.text();
            if text != "wait" && !NODE_BLOCKING.iter().any(|spec| spec.fn_name == text) {
                return;
            }
        }
        let Some(symbol) = self.resolve(target).filter(|&symbol| declared_in_libs(symbol)) else {
            return;
        };
        let Some((call_name, async_alt)) = classify_blocking(symbol) else {
            return;
        };
        let Some((from, from_at)) = self.blocking_owner().cloned() else {
            return;
        };
        self.facts.blocking_calls.push(BlockingCall {
            from,
            from_at,
            in_async: self.in_async,
            call: call_name,
            async_alt,
            at: self.loc(call),
        });
    }
}

fn classify_blocking(symbol: P<Symbol>) -> Option<(&'static str, &'static str)> {
    let name = symbol.name();
    if name == "wait" && owner_name(symbol) == Some("Atomics") {
        return Some(("Atomics.wait", "Atomics.waitAsync"));
    }
    for spec in NODE_BLOCKING {
        if name == spec.fn_name && declared_in_module(symbol, spec.module) {
            return Some((spec.call_name, spec.async_alt));
        }
    }
    None
}

/// Whether `symbol` is declared in Node module `module`: inside `declare module "<module>"` (or `"node:<module>"`),
/// or in a declaration file at `<module>.d.ts` or `<module>/index.d.ts`.
pub(super) fn declared_in_module(symbol: P<Symbol>, module: &str) -> bool {
    symbol.declarations().iter().any(|&decl| {
        let mut cur = decl.parent();
        while let Some(node) = cur {
            if node.kind() == Kind::ModuleDeclaration
                && let Some(name) = node.name()
            {
                let text = name.text();
                if text == module || text.strip_prefix("node:") == Some(module) {
                    return true;
                }
            }
            cur = node.parent();
        }
        ast::get_source_file_of_node(decl).is_some_and(|file| ends_with_module_dts(file.file_name(), module))
    })
}

fn ends_with_module_dts(path: &str, module: &str) -> bool {
    let Some(stem) = path.strip_suffix(".d.ts") else {
        return false;
    };
    let stem = stem.strip_suffix("/index").unwrap_or(stem);
    stem.strip_suffix(module).is_some_and(|prefix| prefix.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::ends_with_module_dts;

    #[test]
    fn matches_module_dts_without_allocating() {
        assert!(ends_with_module_dts("/node_modules/@types/node/fs.d.ts", "fs"));
        assert!(ends_with_module_dts("/node_modules/@types/node/fs/index.d.ts", "fs"));
        assert!(!ends_with_module_dts("/node_modules/@types/node/myfs.d.ts", "fs"));
        assert!(!ends_with_module_dts("/node_modules/@types/node/fs/index/index.d.ts", "fs"));
        assert!(!ends_with_module_dts("fs.d.ts", "fs"));
    }
}
