// Transactional OPFS model for Node tests; browser tests use real OPFS.
export function fakeOpfs() {
  const files = new Map();
  const locks = new Set();
  const stats = { closes: 0, aborts: 0, reads: 0 };
  return {
    files, stats,
    async removeEntry(name) {
      if (locks.has(name)) throw new DOMException("locked", "NoModificationAllowedError");
      files.delete(name);
    },
    async getFileHandle(name, { create = false } = {}) {
      if (!files.has(name)) {
        if (!create) throw new DOMException("missing", "NotFoundError");
        files.set(name, Buffer.alloc(0));
      }
      return {
        async getFile() { return new Blob([files.get(name)]); },
        async createWritable() {
          let working = Buffer.alloc(0);
          let ended = false;
          return {
            async write(bytes) {
              if (ended) throw new Error("closed");
              working = Buffer.concat([working, Buffer.from(bytes)]);
            },
            async close() { files.set(name, working); ended = true; stats.closes++; },
            async abort() { ended = true; stats.aborts++; },
          };
        },
        async createSyncAccessHandle() {
          if (locks.has(name)) throw new Error("locked");
          locks.add(name);
          let closed = false;
          const check = () => { if (closed) throw new Error("closed"); };
          return {
            getSize() { check(); return files.get(name).length; },
            read(array, { at }) {
              check(); stats.reads++;
              const slice = files.get(name).subarray(at, at + array.length);
              array.set(slice); return slice.length;
            },
            write(bytes, { at }) {
              check();
              let data = files.get(name);
              if (at + bytes.length > data.length) {
                const larger = Buffer.alloc(at + bytes.length);
                data.copy(larger); data = larger;
              }
              data.set(bytes, at); files.set(name, data);
              return bytes.length;
            },
            truncate(size) {
              check(); const data = Buffer.alloc(size);
              files.get(name).copy(data); files.set(name, data);
            },
            flush() { check(); },
            close() { if (!closed) { closed = true; locks.delete(name); } },
          };
        },
      };
    },
  };
}
