# kloader

Unmodified upstream source of `kloader`, the 32-bit iOS loader that copies a
raw image (here a patched iBSS) into RAM through tfp0 and starts it from the
next wake after `IOPMSleepSystem()`: kDFU from a jailbroken iOS.

- Source: <https://github.com/axi0mX/ios-kexec-utils> at
  `7489a645eed2672beb6a895cfd2d6de928aee93c`, the last commit before axi0mX's
  rewrite. `kloader.c` there was last changed by xerub
  (`a1bbca8a8f2847d9c53070e76e0b5d093bda5993`, "a couple of fixes") on winocm's
  original (`54721c85ed51d3a37db6b4ad58f3a1f817c34a47`, 2014).
- `kloader.c` SHA-256 `c64f3252118d65b0ab52f10c8eaadc1dd1d7a989352a6e497075f15fb174296a`,
  `tfp0.plist` SHA-256 `517f29407243b3f9d7252519282e47701a76b810c58000f1d60eb16106ed4d5d`.
- Licence: GPL-2.0-or-later, stated in the header of `kloader.c` (the
  repository has no separate licence file).

This is the kloader that Legacy iOS Kit ships as `resources/kloader/kloader`
(from OdysseusOTA): every message in that binary is in this source. The
iPhone 5 (N42, iOS 8.4.1) reaches kDFU with it. axi0mX's later rewrite in the
same repository adds an automatic wake 2 s after sleep but was not tried on
these boards.

`ios-kloader/build.sh` builds it with Orchard's one change
(`ios-kloader/orchard-wake.patch`).

The build embedded at `crates/runtime/assets/kloader-armv7-ios` is 53,312
bytes with SHA-256
`8f838261f82efdacf88784dee23d60cd51683d7a23f4568517590389a9f16d4f`.
Running the build twice with Xcode 27.0 produced byte-identical files. The
runtime validates that it is an ARMv7 Mach-O before copying it to a device;
`--kloader` and `ORCHARD_KLOADER` remain development overrides.

`ios-kloader/build.sh` refuses any input whose SHA-256 differs from the
documented upstream source or Orchard patch. `ios-kloader/verify-embedded.sh`
starts in a fresh temporary directory, rebuilds, byte-compares the result
with the embedded executable and checks the pinned output hash.
