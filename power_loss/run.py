#!/usr/bin/env python3
"""Power-loss tests in QEMU. See power_loss/README.md.

    power_loss/run.py linux [--fs ext4,ext4-wb,xfs] [--seeds 1-4] [--secs 45] [--jobs 3]
    power_loss/run.py linux --app synced|renamed|churned|unsynced      # the controls
    power_loss/run.py windows [--iso FILE] [--jobs 2]  # NTFS on Windows Server

Needs /dev/kvm, qemu-system-x86_64, busybox (static), e2fsprogs, and apt (to
download a guest kernel; nothing is installed and nothing needs root).
"""

import argparse
import concurrent.futures as cf
import json
import os
import pathlib
import shutil
import subprocess
import sys
import time

REPO = pathlib.Path(__file__).resolve().parent.parent
CACHE = pathlib.Path(
    os.environ.get("FLATS_PL_CACHE", pathlib.Path.home() / ".cache/flats-power-loss")
)
DISK = 128 << 20
ACK_FROM_END = 1 << 20

# name -> (file system, mkfs, mount options). `+` stands for `,`.
FS = {
    "ext4": ("ext4", ["mkfs.ext4", "-q", "-F", "-b", "4096"], ""),
    # No ordering between data and metadata, no replace-via-rename rescue.
    "ext4-wb": (
        "ext4",
        ["mkfs.ext4", "-q", "-F", "-b", "4096"],
        "data=writeback+noauto_da_alloc",
    ),
    "xfs": ("xfs", None, "nouuid"),
}

OPS = {"sim": 400, "bulk": 150}

INIT = """#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t devtmpfs d /dev
mount -t tmpfs -o size=80% t /tmp
for m in libcrc32c virtio_blk xfs; do insmod /mod/$m.ko; done
for i in 1 2 3 4 5 6 7 8 9 10; do [ -b "$FLATS_PL_WAIT" ] && break; sleep 0.2; done
if [ "$FLATS_PL_ROLE" = guest_write ]; then
  o=$(echo "${FLATS_PL_MOUNT:-rw}" | tr + ,)
  mount -t $FLATS_PL_FS -o "$o" /dev/vda /mnt || echo PL NOMOUNT
  export FLATS_PL_ROOT=/mnt FLATS_PL_DISK=/dev/vda
else
  export FLATS_PL_BASE=/dev/vda FLATS_PL_LOG=/dev/vdb
fi
/power_loss --ignored --exact $FLATS_PL_ROLE --nocapture --test-threads=1 2>&1
echo "PL EXIT $?"
sync
umount /mnt 2>/dev/null
poweroff -f
"""


def sh(*cmd, **kw):
    return subprocess.run([str(c) for c in cmd], check=True, **kw)


def fetch_kernel():
    root = CACHE / "linux"
    if not list(root.glob("boot/vmlinuz-*")):
        debs = CACHE / "debs"
        debs.mkdir(parents=True, exist_ok=True)
        dep = subprocess.check_output(
            ["apt-cache", "depends", "linux-image-virtual"], text=True
        )
        image = next(w for w in dep.split() if w.startswith("linux-image-") and w[12].isdigit())
        sh("apt-get", "download", image, image.replace("image", "modules"), "xfsprogs", "libinih1", "liburcu8", cwd=debs)
        for deb in debs.glob("*.deb"):
            sh("dpkg", "-x", deb, CACHE / ("linux" if deb.name.startswith("linux-") else "xfs"))
    return next(root.glob("boot/vmlinuz-*"))


def build(target, env):
    env = {**os.environ, "CARGO_TARGET_DIR": str(REPO / "target/guest"), **env}
    out = subprocess.run(
        ["cargo", "+stable", "test", "--release", "--locked", "--test", "power_loss",
         "--target", target, "--no-run", "--message-format=json"],
        cwd=REPO, env=env, check=True, stdout=subprocess.PIPE, text=True,
    ).stdout
    return pathlib.Path(
        next(m["executable"] for m in map(json.loads, out.splitlines())
             if m.get("executable") and m["target"]["name"] == "power_loss")
    )


def initramfs(exe, kernel, out):
    root = out.with_suffix(".d")
    shutil.rmtree(root, ignore_errors=True)
    for d in ("bin", "mod", "mnt", "tmp", "proc", "sys", "dev"):
        (root / d).mkdir(parents=True)
    shutil.copy(shutil.which("busybox"), root / "bin/busybox")
    shutil.copy(exe, root / "power_loss")
    sh("strip", root / "power_loss")
    for m in ("libcrc32c", "virtio_blk", "xfs"):
        shutil.copy(next((CACHE / "linux/lib/modules").rglob(f"{m}.ko")), root / "mod")
    (root / "init").write_text(INIT)
    (root / "init").chmod(0o755)
    names = subprocess.check_output(["find", ".", "-print0"], cwd=root)
    with open(out, "wb") as f:
        sh("cpio", "-0", "-o", "-H", "newc", "--quiet", cwd=root, input=names, stdout=f)
    shutil.rmtree(root)


def mkfs(fs, img):
    with open(img, "wb") as f:
        f.truncate(DISK - ACK_FROM_END)
    if fs == "xfs":
        env = {**os.environ, "LD_LIBRARY_PATH": str(CACHE / "xfs/usr/lib/x86_64-linux-gnu") + ":" + str(CACHE / "xfs/lib/x86_64-linux-gnu")}
        sh(CACHE / "xfs/sbin/mkfs.xfs", "-q", "-f", img, env=env)
    else:
        sh(*FS[fs][1], img)
    os.truncate(img, DISK)


def recorded(disk, log):
    """QEMU options for a disk with a volatile cache, every request logged.

    virtio-blk, because it has no FUA: the guest has to send real flushes.
    QEMU 6.2's NVMe advertises FUA and then ignores it, which loses synced
    data that a real disk would keep (the `synced` control caught this)."""
    with open(log, "wb") as f:
        f.truncate(16 << 30)  # sparse
    return [
        "-blockdev", f"driver=file,filename={disk},node-name=df,cache.no-flush=on",
        "-blockdev", "driver=raw,file=df,node-name=dr",
        "-blockdev", f"driver=file,filename={log},node-name=lf,cache.no-flush=on",
        "-blockdev", "driver=raw,file=lf,node-name=lr",
        "-blockdev", "driver=blklogwrites,file=dr,log=lr,log-sector-size=512,node-name=rec",
        "-device", "virtio-blk-pci,drive=rec,write-cache=on",
    ]


def boot(kernel, initrd, env, drives, mem, timeout, console):
    args = " ".join(f"{k}={v}" for k, v in env.items() if v != "")
    cmd = [
        "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-smp", "2", "-m", str(mem),
        "-nodefaults", "-no-reboot", "-display", "none", "-serial", "stdio",
        "-kernel", kernel, "-initrd", initrd,
        "-append", f"console=ttyS0 quiet loglevel=3 panic=-1 {args}", *drives,
    ]
    try:
        out = subprocess.run([str(c) for c in cmd], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, timeout=timeout).stdout
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"") + b"\nPL TIMEOUT\n"
    text = out.decode(errors="replace").replace("\r", "")
    console.write_text(text)
    return text


# ---------------------------------------------------------------------------
# Windows
# ---------------------------------------------------------------------------

PART_AT = 1 << 20
PART_BYTES = DISK - ACK_FROM_END - PART_AT
WIN = CACHE / "win"


def genisoimage(label, src, out):
    tools = CACHE / "tools"
    exe = shutil.which("genisoimage") or tools / "usr/bin/genisoimage"
    if not pathlib.Path(exe).exists():
        (tools / "debs").mkdir(parents=True, exist_ok=True)
        sh("apt-get", "download", "genisoimage", cwd=tools / "debs")
        for deb in (tools / "debs").glob("genisoimage*.deb"):
            sh("dpkg", "-x", deb, tools)
    sh(exe, "-quiet", "-J", "-r", "-V", label, "-o", out, src)


def sata(i, spec, **props):
    extra = "".join(f",{k.replace('_', '-')}={v}" for k, v in props.items())
    kind = "ide-cd" if "media=cdrom" in spec else "ide-hd"
    return ["-drive", f"{spec},if=none,id=s{i}", "-device", f"{kind},drive=s{i},bus=ahci.{i}{extra}"]


def win_vm(serial, *more, mem=2048):
    return ["qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-smp", "4", "-m", str(mem),
            "-machine", "pc", "-nodefaults", "-vga", "std", "-display", "none", "-rtc", "base=localtime",
            "-serial", serial, "-device", "ich9-ahci,id=ahci", *map(str, more)]


def win_install(iso):
    """Unattended install of the evaluation ISO: about five minutes, once."""
    WIN.mkdir(parents=True, exist_ok=True)
    genisoimage("PLSEED", REPO / "power_loss/windows", WIN / "seed.iso")
    img = WIN / "installing.qcow2"
    sh("qemu-img", "create", "-q", "-f", "qcow2", img, "24G")
    out = subprocess.run(win_vm(
        "stdio",
        *sata(0, f"file={img},cache=unsafe,discard=unmap", bootindex=2),
        *sata(1, f"file={iso},media=cdrom,readonly=on", bootindex=1),
        *sata(2, f"file={WIN / 'seed.iso'},media=cdrom,readonly=on"), mem=2560),
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=3600).stdout
    if b"PL INSTALLED" not in out:
        sys.exit("the Windows install did not finish")
    img.rename(WIN / "windows.qcow2")


def win_boot(d, name, exe, env, script, disks, timeout):
    """Boot a throwaway overlay of the installed image and run `script` in it."""
    job = d / f"{name}.job"
    shutil.rmtree(job, ignore_errors=True)
    job.mkdir()
    if exe:
        shutil.copy(exe, job / "power_loss.exe")
    sets = "".join(f"$env:{k}='{v}'\n" for k, v in env.items() if v != "")
    (job / "job.ps1").write_text(sets + script)
    genisoimage("PLJOB", job, d / f"{name}.iso")
    shutil.rmtree(job)
    over = d / f"{name}.qcow2"
    sh("qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", WIN / "windows.qcow2", over)
    cmd = win_vm("stdio", *sata(0, f"file={over},cache=unsafe", bootindex=1),
                 *sata(1, f"file={d / (name + '.iso')},media=cdrom,readonly=on"), *disks)
    try:
        out = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, timeout=timeout).stdout
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"") + b"\nPL TIMEOUT\n"
    over.unlink()
    text = out.decode(errors="replace").replace("\r", "")
    (d / f"{name}.txt").write_text(text)
    return text


# The disk whose serial is $serial, online and writable; its volume on S:.
PS_DISK = """
function Take($serial) {
  $k = Get-Disk | ? { $_.SerialNumber -match $serial }
  if ($k.IsOffline) { Set-Disk -Number $k.Number -IsOffline $false }
  if ($k.IsReadOnly) { Set-Disk -Number $k.Number -IsReadOnly $false }
  $k.Number
}
function Letter($n) {
  $p = Get-Partition -DiskNumber $n -PartitionNumber 1
  if ($p.DriveLetter -ne 'S') { Set-Partition -DiskNumber $n -PartitionNumber 1 -NewDriveLetter S }
}
"""
PS_FORMAT = PS_DISK + f"""
$n = Take 'PLDATA'
Initialize-Disk -Number $n -PartitionStyle MBR
New-Partition -DiskNumber $n -Offset {PART_AT} -Size {PART_BYTES} -DriveLetter S | Out-Null
Format-Volume -DriveLetter S -FileSystem NTFS -Confirm:$false | Out-Null
Get-Partition -DiskNumber $n | % {{ "PL PART $($_.Offset) $($_.Size)" }}
"""
PS_WRITE = PS_DISK + r"""
$n = Take 'PLDATA'; Letter $n
$env:FLATS_PL_ROOT = 'S:\'; $env:FLATS_PL_DISK = "\\.\PhysicalDrive$n"
& "$env:PLJOB\power_loss.exe" --ignored --exact guest_write --nocapture --test-threads=1
"""
PS_VERIFY = PS_DISK + r"""
$n = Take 'PLSCRATCH'; Letter $n
$b = (Get-Disk | ? { $_.SerialNumber -match 'PLBASE' }).Number
$l = (Get-Disk | ? { $_.SerialNumber -match 'PLLOG' }).Number
$env:FLATS_PL_BASE = "\\.\PhysicalDrive$b"; $env:FLATS_PL_LOG = "\\.\PhysicalDrive$l"
& "$env:PLJOB\power_loss.exe" --ignored --exact guest_verify --nocapture --test-threads=1
"""


def ntfs_base():
    """An empty NTFS volume, formatted by Windows itself. Made once."""
    base = WIN / "ntfs.img"
    if not base.exists():
        tmp = WIN / "ntfs.tmp"
        with open(tmp, "wb") as f:
            f.truncate(DISK)
        text = win_boot(WIN, "format", None, {}, PS_FORMAT,
                        sata(2, f"file={tmp},format=raw,cache=unsafe", serial="PLDATA"), 300)
        if f"PL PART {PART_AT} {PART_BYTES}" not in text:
            sys.exit(f"formatting failed:\n{text}")
        tmp.rename(base)
    return base


def win_recorded(disk, log):
    opts = recorded(disk, log)[:-2]
    return [*opts, "-device", "ide-hd,drive=rec,bus=ahci.2,serial=PLDATA,write-cache=on"]


def one(a, kernel, initrd, exe, load, fs, seed):
    """One seed on one file system: generation 1, then 2 from a state a cut left."""
    d = a.out / f"{a.app}-{load}-{fs}-{seed}"
    if not a.reuse:
        shutil.rmtree(d, ignore_errors=True)
        d.mkdir(parents=True)
    windows = a.os == "windows"
    kind, _, mount = ("ntfs", None, "") if windows else FS[fs]
    env = {"FLATS_PL_SEED": seed, "FLATS_PL_APP": a.app, "FLATS_PL_FS": kind,
           "FLATS_PL_DISK_BYTES": DISK, "FLATS_PL_OPS": a.ops or OPS[load], "FLATS_PL_LOAD": load, "FLATS_PL_MOUNT": mount}
    base, acked, lines = d / "base1.img", 0, []
    if windows:
        env |= {"FLATS_PL_PART_AT": PART_AT, "FLATS_PL_PART_BYTES": PART_BYTES}
    if a.reuse:
        pass
    elif windows:
        sh("cp", "--sparse=always", ntfs_base(), base)
    else:
        mkfs(fs, base)
    gens = 1 if a.app != "flats" else a.generations
    for g in range(1, gens + 1):
        disk, log = d / "disk.img", d / f"log{g}"
        t = time.time()
        if a.reuse:
            text = "PL WROTE"
            disk.touch()
        else:
            sh("cp", "--sparse=always", base, disk)
        if a.reuse:
            pass
        elif windows:
            text = win_boot(d, f"write{g}", a.exe, {**env, "FLATS_PL_ACKED": acked}, PS_WRITE, win_recorded(disk, log), 400)
        else:
            text = boot(kernel, initrd,
                        {**env, "FLATS_PL_ROLE": "guest_write", "FLATS_PL_ACKED": acked, "FLATS_PL_WAIT": "/dev/vda"},
                        recorded(disk, log), 768, 180, d / f"write{g}.txt")
        disk.unlink()
        if "PL WROTE" not in text:
            why = " | ".join(x for x in text.splitlines()[-25:] if "panicked" in x or "PL " in x or "op " in x or "called" in x)
            lines.append(f"PL FAIL gen={g} WORKLOAD: {why or text[-300:]!r}")
            break
        wrote = time.time() - t
        cut = {"FLATS_PL_CUT": a.cut} if a.cut else {}
        if windows:
            scratch = d / "scratch.img"
            sh("cp", "--sparse=always", ntfs_base(), scratch)
            text = win_boot(d, f"verify{g}", a.exe, {**env, "FLATS_PL_SECS": a.secs, **cut}, PS_VERIFY, [
                *sata(2, f"file={scratch},format=raw,cache=unsafe", serial="PLSCRATCH"),
                *sata(3, f"file={base},format=raw,snapshot=on", serial="PLBASE"),
                *sata(4, f"file={log},format=raw,snapshot=on", serial="PLLOG")], a.secs + 400)
            scratch.unlink()
        else:
            ro = [x for i, p in enumerate((base, log)) for x in (
                "-drive", f"file={p},format=raw,if=none,id=v{i},readonly=on", "-device", f"virtio-blk-pci,drive=v{i}")]
            text = boot(kernel, initrd,
                        {**env, "FLATS_PL_ROLE": "guest_verify", "FLATS_PL_SECS": a.secs, "FLATS_PL_WAIT": "/dev/vdb", **cut},
                        ro, 1024, a.secs + 120, d / f"verify{g}.txt")
        got = [x for x in text.splitlines() if x.startswith("PL ") and not x.startswith(("PL EXIT", "PL BOOTED"))]
        lines += [f"{x[:2500]} gen={g}" for x in got]
        summary = next((x for x in got if x.startswith("PL SUMMARY")), None)
        if not summary:
            lines.append(f"PL FAIL gen={g} HARNESS: no summary; see {d}/verify{g}.txt")
        else:
            n = {k: int(v) for k, v in (w.split("=") for w in summary.split()[2:6])}
            if n["unmountable"] * 5 > n["states"] or n["states"] == 0:
                lines.append(f"PL FAIL gen={g} HARNESS: {n['unmountable']} of {n['states']} states never got checked")
        lines.append(f"PL TIME gen={g} workload={wrote:.1f}s")
        if g < gens:
            nxt = d / f"base{g + 1}.img"
            r = subprocess.run([str(exe), "--ignored", "--exact", "make_state", "--nocapture"], text=True, stdout=subprocess.PIPE,
                               env={**os.environ, **{k: str(v) for k, v in env.items()}, "FLATS_PL_LOG": str(log),
                                    "FLATS_PL_BASE": str(base), "FLATS_PL_CUT_SEED": str(seed), "FLATS_PL_OUT": str(nxt)}, check=True).stdout
            acked = int(r.split("acked=")[1].split()[0])
            base = nxt
    if not any(x.startswith("PL FAIL") for x in lines) and not a.keep:
        for p in d.glob("log*"):
            p.unlink()
    return load, fs, seed, lines


def seeds(s):
    lo, _, hi = s.partition("-")
    return range(int(lo), int(hi or lo) + 1)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("os", choices=["linux", "windows"])
    p.add_argument("--app", default="flats", choices=["flats", "synced", "renamed", "churned", "unsynced"])
    p.add_argument("--fs", default="ext4,ext4-wb,xfs", help="Linux only; Windows is NTFS")
    p.add_argument("--seeds", type=seeds, default=seeds("1-2"))
    p.add_argument("--load", default="sim", help="sim (broad, small), bulk (records of many pages), or both: sim,bulk")
    p.add_argument("--ops", type=int, default=0, help="statements per workload")
    p.add_argument("--secs", type=int, default=45, help="time cutting the power, per recording")
    p.add_argument("--generations", type=int, default=2)
    p.add_argument("--jobs", type=int, default=3, help="VMs at once, about 1 GB each")
    p.add_argument("--iso", help="Windows Server 2022 evaluation ISO, to build the guest the first time")
    p.add_argument("--exe", help="a prebuilt x86_64 Windows test binary (else cross-built)")
    p.add_argument("--cut", help="replay exact cuts, named as in PL FAIL lines, joined by +")
    p.add_argument("--reuse", action="store_true", help="cut the kept recordings in --out again instead of recording")
    p.add_argument("--keep", action="store_true", help="keep recordings that passed")
    p.add_argument("--out", type=pathlib.Path, default=REPO / "target/power-loss")
    a = p.parse_args()
    a.out = a.out.resolve()

    if a.os == "windows":
        a.fs = "ntfs"
        if not (WIN / "windows.qcow2").exists():
            if not a.iso:
                sys.exit("the first run needs --iso (see power_loss/README.md)")
            win_install(a.iso)
        a.exe = a.exe or build("x86_64-pc-windows-gnu", {})
        ntfs_base()
    exe = build("x86_64-unknown-linux-gnu", {"RUSTFLAGS": "-C target-feature=+crt-static"})
    a.out.mkdir(parents=True, exist_ok=True)
    initrd = a.out / f"initrd-{os.getpid()}"
    kernel = None
    if a.os == "linux":
        kernel = fetch_kernel()
        initramfs(exe, kernel, initrd)
    bad = 0
    with cf.ThreadPoolExecutor(a.jobs) as pool:
        jobs = [pool.submit(one, a, kernel, initrd, exe, load, fs, s) for s in a.seeds for load in a.load.split(",") for fs in a.fs.split(",")]
        for j in cf.as_completed(jobs):
            load, fs, seed, lines = j.result()
            failed = sum(x.startswith("PL FAIL") for x in lines)
            bad += failed > 0
            print(f"== {a.app} {load} {fs} seed {seed}: {'FAILED' if failed else 'ok'}", flush=True)
            shown = 0
            for x in lines:
                if x.startswith(("PL FAIL", "PL LEFT", "PL MOUNT", "PL HELD")):
                    shown += 1
                    if shown > 30:
                        continue
                print("  ", x[:1800], flush=True)
    initrd.unlink(missing_ok=True)
    sys.exit(bad > 0)


if __name__ == "__main__":
    main()
