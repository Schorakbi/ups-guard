import struct, sys, os

src, out = sys.argv[1], sys.argv[2]
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
images = [open(os.path.join(src, f'icon-{n}.png'), 'rb').read() for n in sizes]
group = struct.pack('<HHH', 0, 1, len(sizes))
for i, (n, data) in enumerate(zip(sizes, images), start=1):
    d = 0 if n >= 256 else n
    group += struct.pack('<BBBBHHIH', d, d, 0, 0, 1, 32, len(data), i)

LANG = 0x0409
types = [(3, [(i, images[i - 1]) for i in range(1, len(images) + 1)]), (14, [(1, group)])]


def directory(entries):
    return struct.pack('<IIHHHH', 0, 0, 0, 0, 0, len(entries)) + b''.join(struct.pack('<II', a, b) for a, b in entries)


n_names = sum(len(items) for _, items in types)
root_size = 16 + 8 * len(types)
type_sizes = [16 + 8 * len(items) for _, items in types]
lang_size = 16 + 8
types_at = root_size
langs_at = types_at + sum(type_sizes)
data_entries_at = langs_at + lang_size * n_names
blobs_at = data_entries_at + 16 * n_names

blob_offsets = []
pos = blobs_at
all_items = [item for _, items in types for item in items]
for _, data in all_items:
    pos = (pos + 7) & ~7
    blob_offsets.append(pos)
    pos += len(data)

out_bytes = bytearray()
type_entries, at = [], types_at
for (tid, items), size in zip(types, type_sizes):
    type_entries.append((tid, 0x80000000 | at))
    at += size
out_bytes += directory(type_entries)

k = 0
for tid, items in types:
    entries = []
    for name, _ in items:
        entries.append((name, 0x80000000 | (langs_at + lang_size * k)))
        k += 1
    out_bytes += directory(entries)

for k in range(n_names):
    out_bytes += directory([(LANG, data_entries_at + 16 * k)])

relocs = []
for k, (_, data) in enumerate(all_items):
    relocs.append(len(out_bytes))
    out_bytes += struct.pack('<IIII', blob_offsets[k], len(data), 0, 0)

for k, (_, data) in enumerate(all_items):
    while len(out_bytes) < blob_offsets[k]:
        out_bytes += b'\0'
    out_bytes += data
while len(out_bytes) % 4:
    out_bytes += b'\0'

raw_at = 20 + 40
reloc_at = raw_at + len(out_bytes)
sym_at = reloc_at + 10 * len(relocs)

coff = struct.pack('<HHIIIHH', 0x8664, 1, 0, sym_at, 1, 0, 0)
coff += struct.pack('<8sIIIIIIHHI', b'.rsrc', 0, 0, len(out_bytes), raw_at, reloc_at, 0, len(relocs), 0, 0x40000040)
coff += bytes(out_bytes)
for r in relocs:
    coff += struct.pack('<IIH', r, 0, 3)
coff += struct.pack('<8sIhHBB', b'.rsrc', 0, 1, 0, 3, 0)
coff += struct.pack('<I', 4)
open(out, 'wb').write(coff)
print('obj', len(coff), 'resources', n_names)
