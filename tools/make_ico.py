import struct, sys, os
src, out_dir = sys.argv[1], sys.argv[2]
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
images = [open(os.path.join(src, f'icon-{n}.png'), 'rb').read() for n in sizes]

ico = struct.pack('<HHH', 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
for n, data in zip(sizes, images):
    d = 0 if n >= 256 else n
    ico += struct.pack('<BBBBHHII', d, d, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
ico += b''.join(images)
open(os.path.join(out_dir, 'upsguard.ico'), 'wb').write(ico)
print('ico', len(ico))
