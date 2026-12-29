# Power-loss tests

Killing a process keeps the OS page cache, so it can't show a missing fsync.
These tests cut the power instead, on a real kernel and file system, in QEMU.

```
1. RECORD   boot a VM; its disk logs every write and flush, in order
            run a seeded workload; after each op, write "N ops done"
            to a raw sector of the same disk (so acks are in the log too)
2. CUT      pick a point in the log. What survives:
              everything before the last flush  +  some of what came after
3. CHECK    mount that disk, open the database:
              every acknowledged op is there, at most one more
              opening twice gives the same answer
              the workload carries on from there
            repeat 2-3 until time is up, collecting every failure
4. AGAIN    record a second run that STARTS from a cut disk, and cut that
```

"Some of what came after" is one of:

| cut | survivors of the unflushed writes |
|---|---|
| `all` | all (what killing a VM tests) |
| `flushed` | none |
| `subset` | each write or not, at random (reordering) |
| `torn` | each 4 KiB block or not, at random |
| `shred` | each 512-byte sector or not, at random (Linux only) |

## Running

```sh
power_loss/run.py linux --seeds 1-4 --load sim,bulk      # ext4, ext4 writeback, xfs
power_loss/run.py windows --iso SERVER_EVAL.iso          # first time: installs the guest
power_loss/run.py windows --seeds 1-2 --secs 240 --jobs 2
power_loss/run.py linux --app synced                     # controls, see below

# a failure: record once with --keep, then replay its cut
power_loss/run.py linux --seeds 7 --fs xfs --reuse --cut 544:torn:9913 --out DIR
```

Needs `/dev/kvm`, `qemu-system-x86_64` (6.2+), a static `busybox`, `e2fsprogs`
and `apt`. Nothing is installed and nothing needs root: guest kernels and tools
are unpacked under `~/.cache/flats-power-loss`. Allow 1 GB of memory per Linux
VM (`--jobs`) and 2 GB per Windows one. Windows needs the free Server 2022
evaluation ISO, and either `x86_64-w64-mingw32-gcc` on the PATH with the
`x86_64-pc-windows-gnu` target, or `--exe` with a test binary built elsewhere.

The guest roles and the replayer are `tests/power_loss.rs`. A plain `cargo test`
runs only the replayer's own tests.

## Controls: read these before believing a result

| `--app` | what it does | must |
|---|---|---|
| `synced` | append, fsync, ack | pass |
| `renamed` | write temp, fsync, rename over, fsync directory, ack | pass |
| `churned` | both, beside a thread making unsynced file traffic | pass; **fails on NTFS** |
| `unsynced` | append, ack | fail |

- **NTFS fails `churned`** on rare cuts, with no database involved: its rename
  over an existing file isn't atomic across a power cut, and torn or reordered
  writes can leave names that no longer open. So on Windows a `subset` or `torn`
  failure may start in NTFS. What the database then does about it is still ours.
- **The recorded disk is virtio-blk, not NVMe.** QEMU 6.2's NVMe advertises
  forced writes (FUA) and ignores them, which loses synced data no real disk
  would. The `synced` control caught it.
