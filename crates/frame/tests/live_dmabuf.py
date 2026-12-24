# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Feeds real dmabufs to the ignored `live_dmabuf` test in channel.rs.

Allocates one buffer with GBM on the NVIDIA render node and one udmabuf,
and sends each, as a FrameReady message with its fd, over a
SOCK_SEQPACKET socket the test connects to. No compositor is involved:
the buffers are never imported anywhere.

It only ever opens /dev/dri/renderD128, and refuses to run unless that
node's driver is `nvidia`: importing onto the Intel iGPU is what preceded
the compositor crash of spike S5d.

    python3 -I crates/frame/tests/live_dmabuf.py -- \\
        cargo nextest run -p frame --run-ignored only -E 'test(live_dmabuf)'
"""

import ctypes
import fcntl
import os
import socket
import struct
import subprocess
import sys
import tempfile

NODE = "/dev/dri/renderD128"


def frame_ready():
    # The 104-byte FrameReady of crates/frame/src/wire.rs: slot 0, 256x256
    # AB24 LINEAR, one plane of stride 1024.
    body = struct.pack("<IIIIQII", 0, 256, 256, int.from_bytes(b"AB24", "little"), 0, 1, 0)
    body += struct.pack("<II", 0, 1024) + bytes(24) + struct.pack("<QQQ", 0, 0, 1)
    header = b"TNFP" + struct.pack("<HHII", 1, 0x0102, 16 + len(body), 0)
    return header + body


def gbm_buffer():
    st = os.stat(NODE)
    driver = os.path.basename(
        os.readlink(f"/sys/dev/char/{os.major(st.st_rdev)}:{os.minor(st.st_rdev)}/device/driver")
    )
    if driver != "nvidia":
        sys.exit(f"{NODE} is driven by {driver}, not nvidia: refusing")
    gbm = ctypes.CDLL("libgbm.so.1")
    gbm.gbm_create_device.restype = ctypes.c_void_p
    gbm.gbm_create_device.argtypes = [ctypes.c_int]
    gbm.gbm_bo_create.restype = ctypes.c_void_p
    gbm.gbm_bo_create.argtypes = [ctypes.c_void_p] + [ctypes.c_uint32] * 4
    gbm.gbm_bo_get_fd.argtypes = [ctypes.c_void_p]
    node = os.open(NODE, os.O_RDWR | os.O_CLOEXEC)
    dev = gbm.gbm_create_device(node)
    abgr = int.from_bytes(b"AB24", "little")
    bo = gbm.gbm_bo_create(dev, 256, 256, abgr, 1 << 2)  # GBM_BO_USE_RENDERING
    if not bo:
        sys.exit("gbm_bo_create failed")
    return gbm.gbm_bo_get_fd(bo)


def udmabuf(size=4096):
    backing = os.memfd_create("live-udmabuf", os.MFD_ALLOW_SEALING)
    os.ftruncate(backing, size)
    fcntl.fcntl(backing, 1033, 0x0002)  # F_ADD_SEALS, F_SEAL_SHRINK
    dev = os.open("/dev/udmabuf", os.O_RDWR | os.O_CLOEXEC)
    # struct udmabuf_create { u32 memfd; u32 flags; u64 offset; u64 size; }
    arg = bytearray(struct.pack("IIQQ", backing, 0x01, 0, size))  # UDMABUF_FLAGS_CLOEXEC
    request = (1 << 30) | (len(arg) << 16) | (ord("u") << 8) | 0x42  # UDMABUF_CREATE
    return fcntl.ioctl(dev, request, arg, True)


def main():
    if "--" not in sys.argv:
        sys.exit(__doc__)
    command = sys.argv[sys.argv.index("--") + 1 :]
    buffers = [("drm", gbm_buffer()), ("udmabuf", udmabuf())]
    # Sizes as Python's own lseek sees them, to compare with the crate's.
    expect = ",".join(f"{name}:{os.lseek(fd, 0, os.SEEK_END)}" for name, fd in buffers)
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "frame.sock")
        server = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        server.bind(path)
        server.listen(1)
        env = dict(os.environ, FRAME_LIVE_SOCKET=path, FRAME_LIVE_EXPECT=expect)
        child = subprocess.Popen(command, env=env)
        server.settimeout(600)
        conn, _ = server.accept()
        for _, fd in buffers:
            conn.sendmsg([frame_ready()], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, struct.pack("i", fd))])
        sys.exit(child.wait())


main()
