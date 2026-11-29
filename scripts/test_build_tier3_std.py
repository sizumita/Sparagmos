#!/usr/bin/env python3
"""Unit tests for scripts/build-tier3-std.py (Issue #516).

Run with: python3 -m unittest scripts.test_build_tier3_std
(or directly: python3 scripts/test_build_tier3_std.py)

The cargo build itself is not exercised (it needs the pinned
toolchain and minutes of CPU); the pure pieces are: the rlib
collection over cargo's build-std output layout, the probe
source selection per crate set, and the table's own sanity.
"""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
spec = importlib.util.spec_from_file_location(
    "build_tier3_std", Path(__file__).parent / "build-tier3-std.py")
bts = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bts)


class CollectRlibsTest(unittest.TestCase):
    def _out(self, root, crate, files):
        out = root / "build" / crate / "0123abcd" / "out"
        out.mkdir(parents=True)
        for name in files:
            (out / name).write_bytes(b"")
        return out

    def test_collects_std_crates_and_skips_probe(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "aarch64v8r-unknown-none" / "release"
            self._out(root, "core", ["libcore-aaaa.rlib"])
            self._out(root, "alloc", ["liballoc-bbbb.rlib",
                                      "liballoc-bbbb.rmeta"])
            self._out(root, "compiler_builtins",
                      ["libcompiler_builtins-cccc.rlib"])
            self._out(root, bts.PROBE_CRATE, ["libprobe-dddd.rlib"])
            # A deps/ sibling is not part of the build-std layout.
            deps = root / "deps"
            deps.mkdir(parents=True)
            (deps / "libcore-eeee.rlib").write_bytes(b"")
            got = [p.name for p in
                   bts.collect_rlibs(Path(td), "aarch64v8r-unknown-none")]
            self.assertEqual(got, ["liballoc-bbbb.rlib",
                                   "libcompiler_builtins-cccc.rlib",
                                   "libcore-aaaa.rlib"])

    def test_missing_tree_collects_nothing(self):
        with tempfile.TemporaryDirectory() as td:
            self.assertEqual(
                bts.collect_rlibs(Path(td), "avr-none"), [])


class ProbeSourceTest(unittest.TestCase):
    def test_std_set_uses_std(self):
        src = bts.probe_source(("core", "alloc", "std", "panic_unwind"))
        self.assertIn("std::", src)
        self.assertNotIn("no_std", src)

    def test_alloc_set_is_no_std_with_alloc(self):
        src = bts.probe_source(("core", "alloc"))
        self.assertIn("#![no_std]", src)
        self.assertIn("extern crate alloc;", src)

    def test_core_only_set_is_plain_no_std(self):
        src = bts.probe_source(("core",))
        self.assertIn("#![no_std]", src)
        self.assertNotIn("alloc", src)


class TableTest(unittest.TestCase):
    def test_table_is_sane(self):
        for triple, crates in bts.TIER3_STD.items():
            self.assertIn("-", triple)
            self.assertEqual(crates[0], "core")
            self.assertEqual(len(crates), len(set(crates)))

    def test_increment2_entries(self):
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-linux-pauthtest"],
                         ("core", "std", "panic_unwind"))
        self.assertEqual(bts.TIER3_STD["amdgcn-amd-amdhsa"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["avr-none"], ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["riscv32e-unknown-none-elf"],
                         ("core", "alloc"))

    def test_increment3_entries(self):
        full = ("core", "std", "panic_unwind")
        self.assertEqual(bts.TIER3_STD["hexagon-unknown-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["i686-apple-darwin"], full)
        self.assertEqual(bts.TIER3_STD["mips-unknown-linux-gnu"], full)
        self.assertEqual(
            bts.TIER3_STD["mips64-unknown-linux-gnuabi64"], full)
        self.assertEqual(bts.TIER3_STD["powerpc64-ibm-aix"], full)
        self.assertEqual(bts.TIER3_STD["sparc-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["wasm64-unknown-unknown"], full)
        self.assertEqual(bts.TIER3_STD["bpfeb-unknown-none"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["bpfel-unknown-none"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["msp430-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["sparc-unknown-none-elf"],
                         ("core", "alloc"))

    def test_increment4_entries(self):
        full = ("core", "std", "panic_unwind")
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["armv7k-apple-watchos"], full)
        self.assertEqual(bts.TIER3_STD["armv7s-apple-ios"], full)
        self.assertEqual(bts.TIER3_STD["csky-unknown-linux-gnuabiv2"], full)
        self.assertEqual(bts.TIER3_STD["i386-apple-ios"], full)
        self.assertEqual(bts.TIER3_STD["i686-uwp-windows-gnu"], full)
        self.assertEqual(bts.TIER3_STD["mips-unknown-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["mips-unknown-linux-uclibc"], full)
        self.assertEqual(bts.TIER3_STD["mips64-openwrt-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["mips64-unknown-linux-muslabi64"], full)
        self.assertEqual(bts.TIER3_STD["mips64el-unknown-linux-gnuabi64"], full)
        self.assertEqual(bts.TIER3_STD["mips64el-unknown-linux-muslabi64"], full)
        self.assertEqual(bts.TIER3_STD["mipsel-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["mipsel-unknown-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["mipsel-unknown-linux-uclibc"], full)
        self.assertEqual(bts.TIER3_STD["mipsel-unknown-netbsd"], full)
        self.assertEqual(bts.TIER3_STD["mipsisa32r6-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["mipsisa32r6el-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["mipsisa64r6-unknown-linux-gnuabi64"], full)
        self.assertEqual(bts.TIER3_STD["mipsisa64r6el-unknown-linux-gnuabi64"], full)
        self.assertEqual(bts.TIER3_STD["powerpc-unknown-linux-gnuspe"], full)
        self.assertEqual(bts.TIER3_STD["riscv32gc-unknown-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["riscv32gc-unknown-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["riscv64gc-unknown-fuchsia"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-unknown-hermit"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-uwp-windows-gnu"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-trusty"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["aarch64v8r-unknown-none-softfloat"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["armebv7r-none-eabi"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["armebv7r-none-eabihf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["armv5te-none-eabi"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["m68k-unknown-linux-gnu"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["m68k-unknown-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["mips-mti-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["mipsel-mti-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["mipsel-sony-psp"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["mipsel-sony-psx"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["mipsel-unknown-none"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["riscv32em-unknown-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["riscv32emc-unknown-none-elf"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["s390x-unknown-none-softfloat"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["thumbv4t-none-eabi"],
                         ("core", "alloc"))
        self.assertEqual(bts.TIER3_STD["thumbv5te-none-eabi"],
                         ("core", "alloc"))

    def test_increment5_entries(self):
        full = ("core", "std", "panic_unwind")
        self.assertEqual(bts.TIER3_STD["aarch64-uwp-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["arm64_32-apple-watchos"], full)
        self.assertEqual(bts.TIER3_STD["arm64e-apple-darwin"], full)
        self.assertEqual(bts.TIER3_STD["arm64e-apple-ios"], full)
        self.assertEqual(bts.TIER3_STD["arm64e-apple-tvos"], full)
        self.assertEqual(bts.TIER3_STD["i686-uwp-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["i686-win7-windows-gnu"], full)
        self.assertEqual(bts.TIER3_STD["i686-win7-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["thumbv7a-pc-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["thumbv7a-uwp-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-apple-tvos"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-apple-watchos-sim"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-pc-cygwin"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-uwp-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-win7-windows-gnu"], full)
        self.assertEqual(bts.TIER3_STD["x86_64-win7-windows-msvc"], full)
        self.assertEqual(bts.TIER3_STD["x86_64h-apple-darwin"], full)

    def test_increment6_entries(self):
        ca = ("core", "alloc")
        self.assertEqual(bts.TIER3_STD["aarch64-kmc-solid_asp3"], ca)
        self.assertEqual(bts.TIER3_STD["aarch64-nintendo-switch-freestanding"], ca)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-helenos"], ca)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-managarm-mlibc"], ca)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-teeos"], ca)
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-none-softfloat"], ca)
        self.assertEqual(bts.TIER3_STD["armv4t-none-eabi"], ca)
        self.assertEqual(bts.TIER3_STD["armv6-none-eabi"], ca)
        self.assertEqual(bts.TIER3_STD["armv6-none-eabihf"], ca)
        self.assertEqual(bts.TIER3_STD["armv7-rtems-eabihf"], ca)
        self.assertEqual(bts.TIER3_STD["armv7-unknown-trusty"], ca)
        self.assertEqual(bts.TIER3_STD["armv7a-kmc-solid_asp3-eabi"], ca)
        self.assertEqual(bts.TIER3_STD["armv7a-kmc-solid_asp3-eabihf"], ca)
        self.assertEqual(bts.TIER3_STD["hexagon-unknown-none-elf"], ca)
        self.assertEqual(bts.TIER3_STD["hexagon-unknown-qurt"], ca)
        self.assertEqual(bts.TIER3_STD["i686-pc-nto-qnx700"], ca)
        self.assertEqual(bts.TIER3_STD["i686-unknown-helenos"], ca)
        self.assertEqual(bts.TIER3_STD["powerpc-unknown-helenos"], ca)
        self.assertEqual(bts.TIER3_STD["powerpc64-sony-ps3"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32im-risc0-zkvm-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32ima-unknown-none-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32imac-unknown-nuttx-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32imac-unknown-xous-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32imafc-unknown-nuttx-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32imc-unknown-nuttx-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv32imfc-unknown-none-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv64gc-unknown-managarm-mlibc"], ca)
        self.assertEqual(bts.TIER3_STD["riscv64gc-unknown-nuttx-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv64im-unknown-none-elf"], ca)
        self.assertEqual(bts.TIER3_STD["riscv64imac-unknown-nuttx-elf"], ca)
        self.assertEqual(bts.TIER3_STD["sparc64-unknown-helenos"], ca)
        self.assertEqual(bts.TIER3_STD["thumbv6-none-eabi"], ca)
        self.assertEqual(bts.TIER3_STD["thumbv7a-vex-v5"], ca)
        self.assertEqual(bts.TIER3_STD["x86_64-lynx-lynxos178"], ca)
        self.assertEqual(bts.TIER3_STD["x86_64-unknown-helenos"], ca)
        self.assertEqual(bts.TIER3_STD["x86_64-unknown-linux-none"], ca)
        self.assertEqual(bts.TIER3_STD["x86_64-unknown-managarm-mlibc"], ca)
        self.assertEqual(bts.TIER3_STD["x86_64-unknown-trusty"], ca)
        self.assertEqual(bts.TIER3_STD["xtensa-esp32s2-none-elf"], ca)
        self.assertEqual(bts.TIER3_STD["xtensa-esp32s3-none-elf"], ca)

    def test_increment7_entries(self):
        full = ("core", "std", "panic_unwind")
        self.assertEqual(bts.TIER3_STD["aarch64-oe-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-hermit"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-illumos"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-l4re-uclibc"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-linux-gnu_ilp32"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-netbsd"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-nto-qnx700"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-nto-qnx710"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-nto-qnx710_iosock"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-nuttx"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-openbsd"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-qnx"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-unknown-redox"], full)
        self.assertEqual(bts.TIER3_STD["aarch64-wrs-vxworks"], full)
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-hermit"], full)
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-linux-gnu_ilp32"], full)
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-linux-musl"], full)
        self.assertEqual(bts.TIER3_STD["aarch64_be-unknown-netbsd"], full)
        self.assertEqual(bts.TIER3_STD["armeb-unknown-linux-gnueabi"], full)
        self.assertEqual(bts.TIER3_STD["armv4t-unknown-linux-gnueabi"], full)
        self.assertEqual(bts.TIER3_STD["armv5te-unknown-linux-uclibceabi"], full)
        self.assertEqual(bts.TIER3_STD["armv6-unknown-freebsd"], full)
        self.assertEqual(bts.TIER3_STD["armv6-unknown-netbsd-eabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv6k-nintendo-3ds"], full)
        self.assertEqual(bts.TIER3_STD["armv7-oe-linux-gnueabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv7-sony-vita-newlibeabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv7-unknown-freebsd"], full)
        self.assertEqual(bts.TIER3_STD["armv7-unknown-linux-uclibceabi"], full)
        self.assertEqual(bts.TIER3_STD["armv7-unknown-linux-uclibceabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv7-unknown-netbsd-eabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv7-wrs-vxworks-eabihf"], full)
        self.assertEqual(bts.TIER3_STD["armv7a-nuttx-eabi"], full)
        self.assertEqual(bts.TIER3_STD["armv7a-nuttx-eabihf"], full)
        self.assertEqual(bts.TIER3_STD["csky-unknown-linux-gnuabiv2hf"], full)
        self.assertEqual(bts.TIER3_STD["i586-unknown-netbsd"], full)
        self.assertEqual(bts.TIER3_STD["i586-unknown-redox"], full)
        self.assertEqual(bts.TIER3_STD["i686-oe-linux-gnu"], full)
        self.assertEqual(bts.TIER3_STD["i686-unknown-haiku"], full)
        self.assertEqual(bts.TIER3_STD["i686-unknown-hurd-gnu"], full)
        self.assertEqual(bts.TIER3_STD["i686-unknown-netbsd"], full)

    def test_table_entry_set_is_the_union(self):
        self.assertEqual(set(bts.TIER3_STD), {
            "aarch64-kmc-solid_asp3",
            "aarch64-nintendo-switch-freestanding",
            "aarch64-oe-linux-gnu",
            "aarch64-unknown-helenos",
            "aarch64-unknown-hermit",
            "aarch64-unknown-illumos",
            "aarch64-unknown-l4re-uclibc",
            "aarch64-unknown-linux-gnu_ilp32",
            "aarch64-unknown-linux-pauthtest",
            "aarch64-unknown-managarm-mlibc",
            "aarch64-unknown-netbsd",
            "aarch64-unknown-nto-qnx700",
            "aarch64-unknown-nto-qnx710",
            "aarch64-unknown-nto-qnx710_iosock",
            "aarch64-unknown-nuttx",
            "aarch64-unknown-openbsd",
            "aarch64-unknown-qnx",
            "aarch64-unknown-redox",
            "aarch64-unknown-teeos",
            "aarch64-unknown-trusty",
            "aarch64-uwp-windows-msvc",
            "aarch64-wrs-vxworks",
            "aarch64_be-unknown-hermit",
            "aarch64_be-unknown-linux-gnu",
            "aarch64_be-unknown-linux-gnu_ilp32",
            "aarch64_be-unknown-linux-musl",
            "aarch64_be-unknown-netbsd",
            "aarch64_be-unknown-none-softfloat",
            "aarch64v8r-unknown-none",
            "aarch64v8r-unknown-none-softfloat",
            "amdgcn-amd-amdhsa",
            "arm64_32-apple-watchos",
            "arm64e-apple-darwin",
            "arm64e-apple-ios",
            "arm64e-apple-tvos",
            "armeb-unknown-linux-gnueabi",
            "armebv7r-none-eabi",
            "armebv7r-none-eabihf",
            "armv4t-none-eabi",
            "armv4t-unknown-linux-gnueabi",
            "armv5te-none-eabi",
            "armv5te-unknown-linux-uclibceabi",
            "armv6-none-eabi",
            "armv6-none-eabihf",
            "armv6-unknown-freebsd",
            "armv6-unknown-netbsd-eabihf",
            "armv6k-nintendo-3ds",
            "armv7-oe-linux-gnueabihf",
            "armv7-rtems-eabihf",
            "armv7-sony-vita-newlibeabihf",
            "armv7-unknown-freebsd",
            "armv7-unknown-linux-uclibceabi",
            "armv7-unknown-linux-uclibceabihf",
            "armv7-unknown-netbsd-eabihf",
            "armv7-unknown-trusty",
            "armv7-wrs-vxworks-eabihf",
            "armv7a-kmc-solid_asp3-eabi",
            "armv7a-kmc-solid_asp3-eabihf",
            "armv7a-nuttx-eabi",
            "armv7a-nuttx-eabihf",
            "armv7k-apple-watchos",
            "armv7s-apple-ios",
            "avr-none",
            "bpfeb-unknown-none",
            "bpfel-unknown-none",
            "csky-unknown-linux-gnuabiv2",
            "csky-unknown-linux-gnuabiv2hf",
            "hexagon-unknown-linux-musl",
            "hexagon-unknown-none-elf",
            "hexagon-unknown-qurt",
            "i386-apple-ios",
            "i586-unknown-netbsd",
            "i586-unknown-redox",
            "i686-apple-darwin",
            "i686-oe-linux-gnu",
            "i686-pc-nto-qnx700",
            "i686-unknown-haiku",
            "i686-unknown-helenos",
            "i686-unknown-hurd-gnu",
            "i686-unknown-netbsd",
            "i686-uwp-windows-gnu",
            "i686-uwp-windows-msvc",
            "i686-win7-windows-gnu",
            "i686-win7-windows-msvc",
            "m68k-unknown-linux-gnu",
            "m68k-unknown-none-elf",
            "mips-mti-none-elf",
            "mips-unknown-linux-gnu",
            "mips-unknown-linux-musl",
            "mips-unknown-linux-uclibc",
            "mips64-openwrt-linux-musl",
            "mips64-unknown-linux-gnuabi64",
            "mips64-unknown-linux-muslabi64",
            "mips64el-unknown-linux-gnuabi64",
            "mips64el-unknown-linux-muslabi64",
            "mipsel-mti-none-elf",
            "mipsel-sony-psp",
            "mipsel-sony-psx",
            "mipsel-unknown-linux-gnu",
            "mipsel-unknown-linux-musl",
            "mipsel-unknown-linux-uclibc",
            "mipsel-unknown-netbsd",
            "mipsel-unknown-none",
            "mipsisa32r6-unknown-linux-gnu",
            "mipsisa32r6el-unknown-linux-gnu",
            "mipsisa64r6-unknown-linux-gnuabi64",
            "mipsisa64r6el-unknown-linux-gnuabi64",
            "msp430-none-elf",
            "powerpc-unknown-helenos",
            "powerpc-unknown-linux-gnuspe",
            "powerpc64-ibm-aix",
            "powerpc64-sony-ps3",
            "riscv32e-unknown-none-elf",
            "riscv32em-unknown-none-elf",
            "riscv32emc-unknown-none-elf",
            "riscv32gc-unknown-linux-gnu",
            "riscv32gc-unknown-linux-musl",
            "riscv32im-risc0-zkvm-elf",
            "riscv32ima-unknown-none-elf",
            "riscv32imac-unknown-nuttx-elf",
            "riscv32imac-unknown-xous-elf",
            "riscv32imafc-unknown-nuttx-elf",
            "riscv32imc-unknown-nuttx-elf",
            "riscv32imfc-unknown-none-elf",
            "riscv64gc-unknown-fuchsia",
            "riscv64gc-unknown-managarm-mlibc",
            "riscv64gc-unknown-nuttx-elf",
            "riscv64im-unknown-none-elf",
            "riscv64imac-unknown-nuttx-elf",
            "s390x-unknown-none-softfloat",
            "sparc-unknown-linux-gnu",
            "sparc-unknown-none-elf",
            "sparc64-unknown-helenos",
            "thumbv4t-none-eabi",
            "thumbv5te-none-eabi",
            "thumbv6-none-eabi",
            "thumbv7a-pc-windows-msvc",
            "thumbv7a-uwp-windows-msvc",
            "thumbv7a-vex-v5",
            "wasm64-unknown-unknown",
            "x86_64-apple-tvos",
            "x86_64-apple-watchos-sim",
            "x86_64-lynx-lynxos178",
            "x86_64-pc-cygwin",
            "x86_64-unknown-helenos",
            "x86_64-unknown-hermit",
            "x86_64-unknown-linux-none",
            "x86_64-unknown-managarm-mlibc",
            "x86_64-unknown-trusty",
            "x86_64-uwp-windows-gnu",
            "x86_64-uwp-windows-msvc",
            "x86_64-win7-windows-gnu",
            "x86_64-win7-windows-msvc",
            "x86_64h-apple-darwin",
            "xtensa-esp32s2-none-elf",
            "xtensa-esp32s3-none-elf",
        })


class TargetCpuTest(unittest.TestCase):
    def test_cpu_table_only_names_table_triples(self):
        for triple in bts.TIER3_TARGET_CPU:
            self.assertIn(triple, bts.TIER3_STD)

    def test_env_scopes_rustflags_to_the_target(self):
        self.assertEqual(
            bts.target_cpu_env("amdgcn-amd-amdhsa"),
            {"CARGO_TARGET_AMDGCN_AMD_AMDHSA_RUSTFLAGS":
             "-C target-cpu=gfx900"})
        self.assertEqual(
            bts.target_cpu_env("avr-none"),
            {"CARGO_TARGET_AVR_NONE_RUSTFLAGS":
             "-C target-cpu=atmega328p"})

    def test_env_empty_without_a_pinned_cpu(self):
        self.assertEqual(bts.target_cpu_env("aarch64v8r-unknown-none"), {})
        self.assertEqual(
            bts.target_cpu_env("aarch64-unknown-linux-pauthtest"), {})
        self.assertEqual(bts.target_cpu_env("riscv32e-unknown-none-elf"),
                         {})


class InstalledCoreTest(unittest.TestCase):
    def test_installed_core_detects_libcore(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self.assertFalse(
                bts.installed_core(root, "aarch64v8r-unknown-none"))
            lib = (root / "lib" / "rustlib" /
                   "aarch64v8r-unknown-none" / "lib")
            lib.mkdir(parents=True)
            (lib / "liballoc-aaaa.rlib").write_bytes(b"")
            self.assertFalse(
                bts.installed_core(root, "aarch64v8r-unknown-none"))
            (lib / "libcore-bbbb.rlib").write_bytes(b"")
            self.assertTrue(
                bts.installed_core(root, "aarch64v8r-unknown-none"))


if __name__ == "__main__":
    unittest.main()


class WorkflowCacheTest(unittest.TestCase):
    """The workflows' tier-3 cache blocks must enumerate exactly
    the table's triples: a triple missing from a cache path list
    is rebuilt on every run, and a stale path wastes cache on a
    triple the build no longer installs. All cache keys must
    agree, so a table change bumps every block at once."""

    WORKFLOWS = {
        "flip-diff.yml": 1,
        "official-measure.yml": 2,
    }

    def _workflow(self, name):
        path = (Path(__file__).parent.parent / ".github" /
                "workflows" / name)
        return path.read_text()

    def test_cache_paths_match_table(self):
        import re
        for name, blocks in self.WORKFLOWS.items():
            text = self._workflow(name)
            triples = re.findall(
                r"/lib/rustlib/(\S+)$", text, re.M)
            self.assertEqual(set(triples), set(bts.TIER3_STD),
                             name)
            self.assertEqual(len(triples),
                             blocks * len(bts.TIER3_STD), name)

    def test_cache_keys_agree(self):
        import re
        keys = set()
        for name in self.WORKFLOWS:
            keys.update(re.findall(
                r"key: (tier3-std-\S+)$", self._workflow(name),
                re.M))
        self.assertEqual(len(keys), 1)
