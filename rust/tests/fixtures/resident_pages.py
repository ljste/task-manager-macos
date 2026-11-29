"""Expose a private allocation, a genuinely shared mapping and a copy-on-write mapping."""
import mmap
import os
import tempfile


SIZE = 32 * 1024 * 1024


def touch(mapping: mmap.mmap) -> None:
    for offset in range(0, SIZE, mmap.PAGESIZE):
        mapping[offset] = 1


def sample() -> None:
    with tempfile.TemporaryFile() as backing:
        backing.truncate(SIZE)
        shared = mmap.mmap(backing.fileno(), SIZE, access=mmap.ACCESS_WRITE)
        ready_read, ready_write = os.pipe()
        life_read, life_write = os.pipe()
        peer = os.fork()
        if peer == 0:
            os.close(life_write)
            touch(shared)
            os.write(ready_write, b"1")
            os.read(life_read, 1)
            os._exit(0)

        os.close(ready_write)
        os.close(life_read)
        try:
            assert os.read(ready_read, 1) == b"1"
            private = mmap.mmap(-1, SIZE, flags=mmap.MAP_ANON | mmap.MAP_PRIVATE)
            print("ready", flush=True)
            input()
            touch(private)
            print("private", flush=True)
            input()
            touch(shared)
            print("shared", flush=True)
            input()
            copy = mmap.mmap(backing.fileno(), SIZE, access=mmap.ACCESS_COPY)
            touch(copy)
            print("copy", flush=True)
            input()
        finally:
            os.close(ready_read)
            os.close(life_write)
            os.waitpid(peer, 0)


if __name__ == "__main__":
    sample()
