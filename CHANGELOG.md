# Changelog

What changed for people who use Orchard's tools: the command line (`orchard`)
and the installer and launcher apps. Every pull request that changes what a
user sees or can do adds a line under `[Unreleased]`, in the section of the
program it changes. Every merge to main is released as the next patch
version, with the entries under `[Unreleased]` the previous release didn't
have as its notes; nothing is renamed per release. A minor release's pull
request raises the version in Cargo.toml (e.g. to 0.5.0) and renames
`[Unreleased]` to that version and date (AGENTS.md, Releasing).

## [Unreleased]

### Command line

- `orchard resize` asks how a 32-bit iPhone, iPad or iPod that runs iOS is
  started, as `install` does: kDFU, from its jailbroken iOS, or DFU mode, where
  a Raspberry Pi Pico opens it. `--no-kloader` answers DFU mode.
- `orchard resize --ramdisk` resizes the 32-bit devices too (A5 to A6X:
  iPhone 4s, 5 and 5c, iPad 2, 3 and 4, iPad mini, iPod touch 5, Apple TV 3)
  on iOS up to 10.2.1, whose storage is HFS+ instead of APFS. The device
  gets into pwned DFU mode (checkm8 from a Pico) or, from a jailbroken iOS,
  into kDFU; the command starts Apple's restore system from there, resizes
  iOS with its files moved and restarts into it. Run on an iPhone 4s, smaller and larger again. iOS 10.3 and later
  on these devices isn't handled, nor is the Apple TV 3 of 2013. `--size` takes any size on every device:
  `--size 0`, the whole disk back to iOS, was refused.
- `orchard install` and the other guided commands ask each question once. While
  downloads ran, an answer could take seconds to count, and Device, System and
  Version were asked again meanwhile, with the one before struck out. An answer
  now counts at once, whatever is being downloaded.
- Orchard's cache limit (20 GiB, `ORCHARD_CACHE_BUDGET_GB`) covers the
  downloaded files too, not only the build cache: after each download, and
  before each build, the least recently used go first, such as the root
  images of older releases. A file a running command uses and a download in
  progress always stay. `orchard cache ls` shows the downloads' size beside
  the build cache's (`downloads_size` in `--json`).
- `orchard run` and `orchard launch --disk` guide a device into DFU mode in
  the same steps as every other command: with several connected they ask which
  one, in place of "More than one device connected", and go on with that one.
  `orchard run` takes `--no-kloader`, as `install` and `launch` do.
- `install`, `launch` and `run` ask how a 32-bit iPhone, iPad or iPod that runs
  iOS is started: kDFU, from its jailbroken iOS, or DFU mode, where a Raspberry
  Pi Pico opens it. `--no-kloader` answers DFU mode, and the wait for the Pico
  no longer asks for kDFU mode then.
- orchard no longer crashes ("orchard quit unexpectedly") when nothing reads
  its output any more, as in `orchard … 2>&1 | head`.
- `--device BOARD` no longer says that the named device "is not among these"
  while a connected device has yet to tell which one it is.
- A device that stops answering while it finishes the install (its last
  steps after the system is written) is reported within two minutes, on every
  device: "the install system stopped answering", in the terminal and the
  installer app. On 64-bit devices the install waited for it without end.
  A finishing step that runs for half an hour without ending is reported
  too, and the run log says every minute which step the device is on.
- `orchard install omarchy-a --channel dev` takes the system's `edge` channel
  (and `edge` its `dev`) in a terminal too, in place of "Omarchy A has no dev
  channel".
- While the files that start the device download, the install says
  "Downloading boot files", in the terminal and the window.
- An installed system's `ssh` name is its device's model: `ssh iphone-6s`,
  and `iphone-6s-2` for a second one, in place of `iphone` and `iphone-2`.
  A device that has a name keeps it until the next install on it.
- How long a step took is always said in seconds ("Installed Omarchy A in 104
  seconds"), no longer in rounded minutes.
- A terminal window made narrower while a question is open no longer leaves
  a part of the question standing above it.
- `orchard exec` works on a running install system, over the USB cable. It
  ended with "Host key verification failed".
- Where a system's release can't be loaded, `orchard install` says so and
  offers to try again, instead of standing at "Reading the release".
- A cable that loses contact for a moment while you choose a system no longer
  leaves the install at "Starting your iPad".
- `orchard install` goes step by step in the look of `orchard resize`, on
  every device and with every option: the device, the system, the storage,
  DFU mode and the account, answered while the device starts. On 64-bit
  devices the storage comes first, so making room takes two rounds into DFU
  mode instead of three. It shows the boot partition, the new system and what
  stays or is erased, and asks for the password, the PIN and SSH one after
  the other, with Esc to go back. Where more than one access method can make
  room, it asks which, as `orchard resize` does. How to sign in and start the system again
  stands below the finished steps.
  Without a terminal and with `--json` it runs as before.
- `orchard install` is one run of the installer from its start to the
  running system. What a device needs to start (its kernel, its firmware, the
  files and tools of the way in that is in effect) downloads from the moment
  the device is known, and a system from the moment its row is lit in the
  list, so the downloads run while you answer and hold the buttons. A start
  that doesn't work is tried again in the same run, with what was downloaded
  and what you typed. A device that is unplugged, comes back at another port
  or in another mode is followed as the installer app follows it, and a
  question the device has made pointless goes away by itself. What you need
  to know meanwhile (Allow, the cable, another program on the device) stands
  above the open question, which stays.
- The storage question of `orchard install` has the same four rows on every
  device and in every mode it is found in: Split the storage, Erase iPadOS,
  A disk file on this computer (what `--disk` does, now also an answer at
  the question) and Skip this step. A row that can't be taken on the device
  is greyed, and the first that can is lit. A 32-bit iPhone, which was never
  asked, is asked too. An iPad whose iPadOS the resize app doesn't cover can
  choose Erase iPadOS from its iPadOS as well, where the run used to wait
  for a restart.
  A Fire TV Stick is asked before its case is opened. Where the storage is
  shown as bars, the disk file is a key under it (`d`), beside install,
  resize and erase, which always stand in the same order, greyed where they
  can't be taken.
- With more than one device connected, `orchard install`, `launch`, `dfu
  enter` and `resize` ask once which one, in one list with what each runs
  ("iPad Air  iPadOS 12.5.5", "iPhone 4s  Omarchy A"). The run no longer
  takes the first device it identifies and throws its questions away when
  the second one answers: it says "Reading the connected devices" until
  each has said which one it is, for six seconds at most (one that stays
  silent is listed greyed). After the pick the other device can stay
  plugged in; only a start that takes any device (palera1n, checkra1n as
  the start, the ramdisk through Pongo) asks to unplug it, by its name. A
  device plugged in later never takes the run from the one it is for.
- A start that didn't work is never tried again by itself, in `orchard
  install`, `launch`, `dfu enter` and `resize`: "Try again / Leave" stays
  until it is answered, also when the device shows up in DFU mode again
  meanwhile. A device that is back in its own system while the ramdisk is
  being started is asked about at once, not after the start's time limit.
  The question names what was starting ("Starting the ramdisk didn't
  work"), and says it once.
- After a try at DFU mode that ended in the device's own system ("That
  didn't work. Your iPad started iPadOS again."), "How to enter DFU mode"
  is asked again right away, with the way taken last lit, and either answer
  is the way that is taken: through recovery after the buttons, the buttons
  after recovery. The same after a split and after a start that didn't
  work.
- Where the install system can't read the device's storage (an iPhone 4s),
  the run no longer ends with "Something went wrong while writing it": the
  storage question comes back with only the disk file to take, and the
  install goes on into it in the same run, with the account you typed and
  what was downloaded. A run that can't ask ends with "Nothing was written
  to the iPhone."
- `orchard install --disk` on a device whose install system is running
  already no longer hangs on "Starting your iPhone": the device is taken
  through DFU mode once more for an install system that takes the file, and
  a failure of the install system while the system is chosen is shown
  instead of lost.
- On the 32-bit boards, a start of the patched iBSS from a boot ROM that
  checkm8 entered is no longer taken for failed when a Mac loses the reply
  to it ("DFU start on a pwned boot ROM: unknown (error 0xe00002ed)", then
  "Put your iPhone in kDFU mode"): the run looks whether the iBSS runs and
  goes on with the iBEC.
- "Google Chrome is using your iPhone." is said once per program in a run,
  not each time the device comes back on USB.
- A download that was cut off by Ctrl-C, a failure or a kill goes on from
  where it was the next time, instead of from the start: how far the file
  is complete is recorded beside it as it goes, and checked against the
  file before any of it is kept.
- `orchard launch`, `orchard dfu enter` and `orchard resize` run the same
  way for a person at the terminal, step by step in the look of `orchard
  install`. Launch asks which system to start only where several are
  installed, each with its kernel beside it; with nothing installed it
  offers to install one in the same run. It ends with "Started Omarchy A."
  and, where this computer installed the system, how to sign in (`orchard
  shell`). Leaving its list restarts the device into its own system instead
  of leaving it with a black screen. In a resize, Apple's restore system
  downloads from the moment the ramdisk is the way, a device that restarts
  in the middle is looked at again from its own record, and other devices
  have to be unplugged only where the start would take any. The ways with
  an app, a script, `--json`, `--list` and `--from-proxy` work as before.
- The storage screen names a partition after iOS or iPadOS as the system it
  holds (Omarchy A, with its boot partition counted in), and a resize says
  when it removed the system snapshot.
- `--yes` and `--erase-linux` no longer remove the system snapshot that
  holds iOS or iPadOS at its size: only `--remove-snapshot` does, or the
  typed word. A size from `--split` or `--size` that needs the snapshot gone
  asks for the word first, with everything it erases named; without a
  terminal it ends with what would be erased and changes nothing.
- A download that fails while nothing waits for it is fetched again by
  itself. One that a step waits for is said there, with "Try again"; it used
  to end the run wherever it was.
- With several devices connected, the one you pick is the run's: while it
  is off USB the run waits for it by name, with `c` to choose another.
- Ctrl-C tells the installer first, so a device it took into a temporary
  system or into recovery mode is restarted into its own. At a question
  with nothing running behind it, it is leaving, as Esc is: "Nothing was
  changed" and status 8. "Stopped by Ctrl-C." and status 130 are for when
  something runs. Esc leaves every step that only waits.
- Leaving `orchard dfu enter` at a question ends with status 8, as leaving
  `orchard install` does (it was 14). Leaving its steps before they start
  restarts only the device the run is for; it used to take whatever device
  was the only one on USB.
- A password that wasn't taken starts empty: the account's, when it was too
  short, and a running system's or iOS's, when it was wrong. More typed behind
  the dots that stood there was wrong again. The Delete key works in what is
  typed, and "Checking the password" shows while a running system checks it.
- A system named on the command line has its step at once, above the question
  for its version.
- The log's path under a failure stays inside the frame where it is longer
  than the row.
- A list of systems or a release that takes more than half a second to come
  says that it is being read.
- A system names its channels as it likes: the installers show its own names
  and descriptions, and `--channel` takes them. A name the system doesn't have
  is refused with the ones it has.
- `orchard install` can erase iOS and give the system the whole storage, also
  where there is no room beside iOS. It takes one round into DFU mode and
  asks for `erase` after naming what goes.
- iPhone 5: a storage shrink that iOS confirmed on one phone no longer lets
  the install release the storage of another phone in the same run.
- What an install lists as erased is now only what it replaces, in scripts
  and in the app too. Other systems were listed although they always stayed.
- On the A7 (iPad Air, iPad mini 2 and 3, iPhone 5s) `orchard resize` and the
  resize in an install start Apple's restore system without checkra1n and
  Pongo, as on the A8 and A9, and another connected device no longer stops
  them. This start crashed on the A7 before (#393).
- A start that lost the USB connection after the first bootloader goes on from
  there after a replug and a new start, without DFU mode again.
- `orchard dfu enter` goes step by step in the look of `orchard resize`. From
  a running Linux it asks for the system's password and restarts it into
  recovery mode, where it used to give up; when the system doesn't answer over
  USB it says so and lets you replug the cable and try again.
- `orchard dfu enter`, `resize` and `install` ask you to unlock a locked iPhone
  or iPad and go on once it is, instead of waiting without a word. After some
  minutes locked, a Mac stops talking to the device: orchard then reconnects
  it by itself, and asks you to replug the cable only where that fails.
- `orchard resize` and `install` say before the DFU steps when another iPhone or
  iPad has to be unplugged, where the way in takes the first device it finds,
  and go on once it is. They stopped after the DFU steps.
- On a Mac, a start waits until you clicked Allow for the device in its new
  mode; it ended with "no pongo device" when that took a moment. After 15
  seconds it says to plug the cable in again. `orchard resize` now also says
  so when the device doesn't come back by itself.
- `orchard resize` and `install` say so when the device restarts into iOS
  instead of the ramdisk; they waited for it until the time limit.
- `orchard install` fetches the kernel while you take the device to DFU mode and
  says when the start still waits for it; it no longer downloads an app that
  only a running iOS needs. A device that stays off USB after the first
  bootloader is asked for a replug, where the start used to give up.
- After a failed try into DFU mode nothing restarts into recovery mode before
  you press Enter.
- A boot partition that lost its name shows by its partition's name, not as "NO NAME".
- When an iPhone or iPad doesn't come back on USB after `orchard install`
  started it, the install says so and asks you to unplug the cable at the
  device and plug it back in, instead of waiting without a word.
- The warning that another program, such as Brave or ChatGPT, is using your
  iPhone or iPad now also appears when it is connected through a USB hub.
  Orchard only looked at devices plugged straight into the computer (on a
  Mac).
- `orchard devices` shows the ECID and board of an iPhone or iPad that has
  just been unlocked after a restart. It gave the device 0.3 seconds to
  answer and showed a dash after that; now it waits until the device
  answers, and says "still starting" if that takes longer than 5 seconds.
  `--device` and `--ecid` find such a device too.
- When a start stops while the device unwraps the firmware keys, `orchard`
  says at which step, instead of "tool exited with exit status: 1".
- Recovery-mode uploads (`DeviceTree`, `m1n1`, restore images) no longer
  silently lose their first 512 bytes on Linux xHCI hosts when iBoot's DWC2
  data toggle disagrees with the host's after `SET_CONFIGURATION(1)`:
  `Recovery::send` checks iBoot's `filesize` and resends once without
  reopening when it is short by 512 bytes.
- `orchard build` in a Mesa tree no longer falls back to an old copy of
  Omarchy A or the package repository when one of their tags moved (the
  `dev` and `nightly` tags move with every dev build). It said it could not
  reach GitHub, although the network worked, and built from the copy it
  had fetched before; it now takes the newest `main`.
- `orchard install` installs systems that are not a Linux distribution, such
  as an Android image built for one device. Such a release may be for some
  boards only (on any other the install says it doesn't cover the board),
  bring its own kernel (it is then installed, not started: the device
  restarts, and `orchard launch` starts it), and have no account for the
  installer to set, so nothing is asked. Where the system's way in is USB
  debugging, `--usb-debugging` and the question in its place allow it from
  this computer, with this computer's adb key. Such a release says
  `schema = 3`, so installers from before this one end with "this installer
  is out of date" instead of installing it as a Linux (with vgs499p, from
  lineage-idevice).
- Run logs and the logs of the tools Orchard runs no longer contain your
  Apple ID, its password or the code Apple sends, nor the password and PIN
  you choose for the installed system or iOS's root password. They are
  hidden from the moment you type or give them, so a log can be shared as
  it is. Your Apple ID also no longer appears on xtool's command line.
- `orchard run` compresses the firmware it adds to a RAM payload. A payload
  that grew too large was refused by iBoot on the ibss route, and the
  device started iOS instead: a J317's with its camera firmware, 39 MiB.
- iPhone 8, 8 Plus and X: the ibss route no longer ends in iOS again about
  20 seconds after the exploit. Apple's iBSS could take the start for one
  after an abnormal reset and restart the phone before it came up on USB;
  that check is turned off in the iBSS that is sent.
- An install onto the eMMC of a Fire TV Stick (2nd generation) puts its
  kernel in as a package, as every other install does, so the stick gets
  kernel updates with its system updates.
- With an uncompressed ARM64 `Image`, m1n1 now receives the initramfs,
  including the hook that lets `orchard launch --disk` find the host disk.
- Signing in with an Apple ID through xtool (`--access amethyst` for iOS 12
  and 13, and `--access dopamine` on Linux or with `--xtool`) uses xtool
  2.0.0-beta.6, which ends Apple's -29004 "possible environment mismatch"
  and -20970 errors. If you signed in to xtool before, sign in again.
- An install can copy a phone's own firmware from an iOS before APFS (the
  iPhone 5's modem files), where the board's recipe lists it.
- `orchard resize` is one guided command with a new look: it asks for the
  device, the access method and the size, and shows the whole storage, with
  what is erased, before anything is changed. The last question has a way
  back, and leaving is asked once more.
- `orchard resize` makes iOS larger again too, from the ramdisk: up to the
  whole disk, in seconds. `--size` is now the space to free after iOS, and
  `--size 0` gives iOS all of it.
- A resize always erases the partitions after iOS, whatever the size, and
  asks for the word `erase` first.
- The ramdisk is the recommended way on every device before the A11. It is
  always Apple's newest one, whichever iOS is installed.
- `orchard resize` waits for a person without a time limit, and guides the
  device into DFU mode through recovery mode or with the buttons only.
- A key pressed before a question shows no longer answers it.
- `orchard resize` and the installer let iOS go down to what it really needs
  plus 0.5 GB, not rounded up by gigabytes: the leftmost size is that exact
  minimum, the rightmost the whole disk, and between them the arrows go in
  steps of 1 and 10 GB.
- On iOS 12 to 14 a system snapshot that will be removed no longer holds the
  smallest size at nearly the whole disk.
- The ibss route no longer stops with "DFU clear status: unknown (error
  0xe00002ed)" right after gaster on an iPad Pro 12.9-inch from an Apple
  silicon Mac. When the boot ROM's answer to the clear is lost, it gets up to
  three seconds to read idle instead of one read at once.
- `orchard dfu enter`, `run` and `launch` start at once with the board data,
  Pongo and m1n1 already on this computer, however slow the network is.
  Newer ones are fetched in the background and used by the next start;
  `orchard data update` fetches them right away. A device already running iOS
  when the command starts is recognized a second sooner.
- Commands no longer print their internal log lines ("usbmux: through the
  system's usbmuxd", download timings, driver steps) on the terminal. They are
  in the run log.
- When going into DFU mode didn't work and the device started iOS again,
  "Press Enter to restart it into recovery mode" is back as soon as iOS is,
  not about 40 seconds later. The app offers it at once too.
- An install copies the light sensor's factory calibration from iOS, where
  the board's firmware recipe lists it (`aop-als-calibration@1`). The phone's
  own files are now taken directory by directory: a phone whose light sensor
  has none still gets its modem's files, and the other way round.
- `orchard launch` leaves the start to m1n1, as pressing power would: hold a
  volume key to get its boot picker on the device, with every installed
  system and iOS. With several systems the picker shows for five seconds
  first. `--list` and `--entry` choose from the computer as before.
- Firmware files inside a disk image that the IPSW compresses can also be
  read when its DEFLATE stream cannot be followed in place (such as the
  iPad 4's iOS 10.3.3 root filesystem): the image is inflated once into
  the cache, checked against its size and CRC-32, and reused by later
  runs. Disk images whose stored blocks can be followed are still read in
  place.
- Firmware recipes can extract the A8/A8X video encoder firmware from the
  AppleAVEH7 kext in a kernelcache (`aveh7-firmware-from-kernelcache@1`),
  for hardware H.264 encoding (such as the iPad Air 2's `apple/ave-t7001.bin`).
- Android phones that start through U-Boot, first the Samsung Galaxy S6:
  `orchard run --bare --u-boot DIR` builds U-Boot and puts it on the phone in
  Samsung's download mode, after your approval; `orchard run` then starts Linux
  from RAM and `orchard install` installs a system the phone starts by itself.
- Amazon Fire HD 8 / HD 8 Plus (2020, `onyx`) starts Linux through U-Boot's
  fastboot, which is recognized by its USB id `18d1:4ee0` and its
  `product=amazon-onyx`; its MT6631 Wi-Fi/Bluetooth and Goodix touch firmware
  comes from Amazon's Fire OS update, inflated from Brotli as needed, and a
  board that starts another way needs no preloader in `mediatek.toml`.
- `orchard kernel update --kernel TREE` replaces an installed system's own
  kernel with one built from a kernel tree and keeps everything else. If the
  new one can't be put in place, the old one goes back.
- The ramdisk resize asks the storage itself to write its cache out after the
  partition table, and logs a refusal. On an iPad 7 iOS was shrunk but the
  table was back at its old size after the restart, so the installer found no
  room outside iPadOS.
- Galaxy S5: `orchard run`, `orchard launch --disk` and `orchard install`
  refuse a kernel that is too large for lk2nd and say so. lk2nd puts the
  device tree 30 MiB above the kernel whatever the boot image asks for; a
  kernel that unpacks itself past that overwrote it, and the phone stayed on
  lk2nd's menu with nothing on USB.

- The ramdisk route is the default on A7 to A10X devices with iOS 12 or
  later, in `orchard resize` and `orchard install`: iOS is resized from
  Apple's restore system, without starting it and without a jailbreak.
  palera1n, checkra1n, Dopamine and Amethyst stay there by name
  (`--access ROUTE`, `--dopamine`). On the A11, Dopamine is the default
  where it takes the iOS version, with or without a passcode set.
- `orchard resize` with no route named looks at the connected device and,
  in a terminal, asks which of the routes that fit it to take, the default
  first; it no longer goes for palera1n and a device in DFU mode whatever
  is connected. Its lines say iOS on an iPhone.
- With several devices connected, `orchard shell`, `exec`, `push`, `pull`,
  `run`, `launch`, `resize`, `ssh-access`, `kernel`, `capture-adt`,
  `session`, `wait` and the `dfu`, `recovery`, `pongo` and `m1n1` commands
  ask "Which device?" on a terminal and list them by name, as
  `orchard devices` does ("Fire TV Stick (2nd generation)", "iPad 6
  (Wi-Fi)"), with what each runs and its USB location: ↑ ↓ choose, Enter
  goes on, Esc leaves. Without a terminal or with `--json` they still stop
  and say how to name one.
- `--device BOARD` works on every command that works on one device
  (`orchard shell --device j71b`): only devices of that board, beside
  `--location` and `--ecid`.
- `--device` now matches a device that is running iOS: `orchard install` and `orchard launch` no longer wait for an iPhone that is already connected.
- `orchard shell` and `orchard exec` keep a reinstalled system's new SSH
  host key apart from other devices': a Fire TV Stick installed with this
  orchard has its own name for its key, as an iPad has, and a system
  without one no longer fails with "Host key verification failed" after
  `orchard install --ssh` installs it again.
- `orchard resize --ramdisk` and `orchard install --split --ramdisk` go
  through Pongo on the A7 (iPad Air, iPad mini 2 and 3, iPhone 5s), started
  by checkra1n: Apple's restore system crashed there before it could resize
  anything.
- The iPhone 5 GSM (N41) can free the space for an install as the iPhone 5
  (N42) does: once iOS's Data is shrunk to 3 GiB, the partition ends 3 GiB
  after its own start. Before, the end was a fixed address that only fits
  the N42, and on the N41, whose Data starts 240 KiB earlier, it left the
  partition larger than its filesystem.
- A Galaxy S5 no longer needs Heimdall: with the phone in Samsung's
  download mode (Volume Down, Home and Power, then Volume Up),
  `orchard install`, `orchard run` and `orchard launch --disk` put lk2nd
  into its boot partition themselves (lk2nd 23.1, downloaded, checked and
  cached), after you type yes or pass `--yes`; the phone restarts into
  lk2nd's fastboot and the run goes on from there. lk2nd replaces only
  Android's kernel, so Android no longer starts. `orchard run
  --device klte --wait SECONDS` shows the download mode steps and waits
  for the phone.
- `orchard run --device tank` starts Linux on a Fire TV Stick (2nd
  generation) from its boot ROM's download mode, in about 15 s and without
  root: the boot ROM is unlocked, Amazon's own preloader (read from Amazon's
  update, checked and cached) is started from RAM and takes the kernel, its
  device tree and initramfs (the `mediatek-brom` route). A stick that waits
  in its preloader from an earlier start goes on from there. Its Wi-Fi and
  Bluetooth firmware comes from Amazon's update too (the board data's
  `[firmware]`, read once and cached): an install puts it into the system,
  and `orchard run --device tank --firmware` adds it to a RAM boot.
- `orchard install --disk` and `orchard launch --disk` take the Fire TV
  Stick (2nd generation) too: the install makes a disk file with Linux
  installed for this stick, and the launch starts it with that disk served
  from the computer. Each stick is told apart by its chip's own ID. The
  launch waits for the stick's download mode and takes it the moment it
  shows up (the boot ROM gives up after a few seconds without an answer);
  `orchard run --wait` does the same.
- `orchard install --disk` writes the system into the disk file itself
  instead of sending it to the device and back over the cable: on the Fire
  TV Stick an install takes about 1 minute instead of 12. Devices whose
  install program can't take it yet keep the old way.
- Firmware recipes can extract the SGX554MP4 microkernel from an iOS 10
  prelinked kernel with `sgx554-from-kernelcache@1` (`SGXDriver554`), for
  the iPad 4's `apple/sgx554-s5l8955x.fw`.
- Signing in with an Apple ID works again where Orchard signs with xtool
  (`--access dopamine` on Linux, with `--xtool`, and `--access amethyst`):
  it stopped with "Key 'X-Apple-I-MD-M' not found" before asking Apple.
  Orchard now uses xtool 2.0.0-beta.5.
- Signing in with an Apple ID through xtool no longer ends with Apple's
  "503 Service Temporarily Unavailable". The server xtool gets its device
  tokens from describes xtool's made-up Mac as running macOS 10.12, and
  Apple refuses that; Orchard now puts a current macOS version into that
  description, on this computer, on the way from that server to xtool.
  The Apple ID, its password and the code go from xtool to Apple as
  before.
- Logs say which device they are about. A run's log takes the device's
  board into its file name (`…-resize-d201.log`, `…-cli-j71b.log`) and
  names the device, its mode and its USB port in its first lines, and the
  copy of a device's own log is `companion-<board>-….log`: with several
  devices plugged in, or several runs at once, the right log is found
  without opening them. While a device is in DFU mode, recovery mode or
  Pongo, the log also lists the programs that have it open, so another
  program taking the device shows by name. `orchard resize --ramdisk` now
  keeps such a log and prints its path, and copies the device's log every
  second while it resizes: a device that drops off USB leaves its last
  lines on the computer.
- The resize from Apple's restore ramdisk (experimental) takes the A11
  (iPhone 8, 8 Plus, X), started through Pongo. It works only if no
  passcode was set since the phone was last restored: one set right now is
  refused, and `orchard resize` asks about the time before, for
  `--ramdisk` and `--palera1n` alike, since that can't be read off the
  phone. With one set before, even once and removed again, it fails, and
  iOS may stop starting.
- `orchard resize --ramdisk` offers to restart the device into recovery
  mode before DFU mode (press Enter), as the other routes do: DFU mode
  entered by hand from a running iOS lost the start on an iPhone 8 every
  time, and from recovery mode it started. DFU mode by hand still works.
- With `--location`, the installer no longer says for a moment that the
  named device "is not among these" before the device at that port has
  said who it is.

- The resize from Apple's restore ramdisk (experimental) removes the
  system snapshot a restore of iOS 12 to 14 leaves, where you agree to it.
  iOS can't shrink past that snapshot: a freshly restored iPhone 6 Plus
  with 7 of 128 GB used could give up only 2 GB. `orchard resize
  --ramdisk` and the installer's split screen now show the snapshot and
  offer its removal (`--remove-snapshot` answers it); it goes at once,
  with no restart, and iOS starts without it afterwards. Found and worked
  out by ricktav on that iPhone. `orchard resize --ramdisk` can also use
  a ramdisk that `orchard run --apple-ramdisk` started, and the ramdisk
  shell's `prepare` no longer hangs on iOS 12.

- Installing on an iPhone SE copies the phone's own modem files from iOS
  (its baseband ticket, the modem images signed for its iOS, its EFS and
  calibration) into the new system, before anything on the disk changes,
  so mobile data works also after an install that erased iOS. Any board
  whose firmware recipe lists such files (orchard's `unit` section) gets
  the same; the installer and the command line alike.
- An install finds the phone's own modem files also where iOS lists the
  user's encrypted data before them, as on the iPhone 8 Plus. It gave up
  there with "APFS volume is encrypted" and left the files out.
- `orchard run` boots the iPad 4 (A6X) from DFU: its iBEC cannot take the
  generic APTicket patch, so that patch is now best-effort on 32-bit — orchard
  sends the iBEC with the signature patch and without the APTicket bypass when
  the ticket-check cannot be patched, instead of failing the stage.
- Firmware recipes can now assemble the A7 video decoder's FSA image
  from AppleVXD393 in an iOS 12 kernelcache.
- A device already waiting in m1n1 is used as it is, with no DFU round:
  `orchard install` (also with `--disk`), `orchard launch --disk` and
  `orchard run` (a project, a kernel of your own, or a distribution's
  installer system) send what they start through m1n1's proxy. Orchard
  reads the board from the device itself, so `orchard run` and
  `orchard build` also find the platform from a device waiting in m1n1.
  64-bit boards; a 32-bit board still starts from DFU mode.
- `orchard run` and `orchard build` take orchard's newest dev build's recipes
  every time, and with them its published kernel and m1n1: no more compiling
  a kernel because a copy fetched days ago no longer matches the one
  published. Board data is main as it is now for every command. Without a
  network the recipes and board data fetched last are used, with the kernel
  and m1n1 the cache holds for them, so a run that worked once works again
  offline. `orchard data update` is no longer needed for either.
- `orchard run --firmware` (and a project whose run adds the board's
  firmware) makes the board's peripheral firmware once and keeps it: a
  repeat run takes it from the cache instead of taking it apart again.
- `orchard run` and `orchard build` no longer stop with "the kernel tree
  has local edits or commits" on a kernel tree made before the cache moved
  from `orchard2` to `orchard`: the tree is pointed at the current cache and
  moved on as usual. Its edits, if it has any, are kept.
- The `autogo` boot route (`--autogo`, `--boot autogo`) and Project
  Cascadia's loader are gone: the A5 boards start through m1n1 by the
  `ibss` route, like every other 32-bit board. `orchard build` packs a
  32-bit board's payload behind m1n1's 32-bit build, and `orchard inputs`
  no longer takes `--loader BOARD=FILE`. Board data, dev builds and
  releases that still name the route or the loader keep working: what
  belongs to it is left out. `orchard fw build BOARD` without `--chain`
  builds the patched iBoot the `ibss` route starts on every board, instead
  of stopping with "the board offers no boot chain".
- `orchard install --device BOARD` alone limits the run to the attached
  device of that board (`orchard install --disk --device tank`: the Fire TV
  Stick, whatever else is connected); before, `--device` was refused
  without `--kernel` or `--install-tools`. `orchard devices` names the
  Fire TV Stick ("Fire TV Stick (2nd generation)") in its boot ROM's
  download mode and running Linux, by the board data the last install
  used; it no longer shows the stick's hub ("USB2.0 Hub") as the stick's
  product, and leaves out the CPID, BDID and ECID columns where no listed
  device has them. Ctrl-C at one of `orchard install`'s questions says
  "Stopped by Ctrl-C." instead of ending without a word.
- Linux: `--busy-cpu` (`ORCHARD_BUSY_CPU=1`, and the installer's "Keep CPU
  cores busy") keeps the other cores busy at the lowest priority, so they
  only take time nothing else wants. udev, which gives your account the
  device's new USB node when it comes back after checkm8's DFU abort, is no
  longer competing with them while checkra1n 0.12.4 opens that node
  (tools#458).

### Installer and launcher

- While iPadOS shrinks, the status line shows how long the current step has
  run ("current step 35 s"). A shrink step that runs for 45 minutes without
  finishing is reported as a failed split ("A shrink step has run for 45 min
  without finishing. Restart your iPad, then try again."), in the window, the
  terminal and the in-app installer, in place of "still working" without
  end. Real steps take about 40 seconds; the largest one resize-apfs can
  start ends within 27 minutes even on the slowest storage it has measured.
- The shrink through Apple's restore ramdisk, which shrinks iPadOS in one
  step, shows that step's time and is reported as failed once it runs past
  a bound that grows with how much it shrinks: 45 minutes for up to 16 GiB
  and as long again for every further 16 GiB (3 hours for 64 GiB). Before,
  it said "still working" without end.
- "Use the whole iPad instead" also stands where the storage isn't prepared
  yet, for an iPad whose storage can't be split.
- The installer's run log no longer contains your Apple ID, its password or
  the code Apple sends, nor the system's password and PIN or iOS's root
  password: a log can be shared as it is.
- The launcher starts the device the same way: several installed systems are
  chosen on the device's own screen, no longer in the window.
- After "Use the whole iPad instead" the end no longer says that iPadOS
  starts again after a restart, here and in `orchard install`: without
  iPadOS the device comes up in recovery mode. An install that fails there
  no longer says that iPadOS and the data weren't touched.
- An install system that doesn't answer the installer's first question
  gets one fresh try, and if it stays silent the install stops and says
  why, instead of waiting for good without a word.
- The install no longer hangs when the first start fails after the account
  was given and the retry works: the account given before is kept, so
  nobody types it twice, and the install goes on after the files are
  staged (`orchard install` waited for good after "put kernel package").
- Two installs at the same time no longer break each other's download.
  Started while another orchard was downloading the same system, an
  install emptied the file that one was writing, and the first then
  stopped with "SHA-256 is …, the release expects …" although the
  published file was right (seen with an iPad and a Fire TV Stick installed
  side by side). Now the second waits and takes the first's file.
- A download whose checksum doesn't match is fetched once more, in one
  request, before the install stops for it. When the second copy is right
  the install goes on, and the run log says where the first copy differed
  and what it held there (zeros, the file's bytes from another place, or
  other content), with the ranges that had to be asked for again.
- The installer takes the Fire TV Stick (2nd generation), in the window and
  in `orchard install`: "Installing on a Fire TV Stick?" under "Looking for
  a device…" (`f` in the terminal) shows how to put the stick in download
  mode (open it, hold its CLK and GND points together with tweezers while
  plugging it back in), with a drawing of its board where the points light
  up. Once the stick is in download mode its install system starts at once,
  with nothing to press, while the account is typed. Omarchy A takes the
  whole stick: no split, one confirmation that Fire OS is erased after a
  backup of the stick to this computer, the backup first while installing,
  and at the end "Plug the stick into your TV." `orchard resize` says there
  is nothing to resize on the stick, before touching it. The install itself
  writes the stick's own eMMC from the computer: it checks the stick (its
  partitions, boot areas and the RPMB key made from its eMMC) and shows its
  real size before Install, backs its boot areas, the partitions it changes
  and RPMB up into the stick's folder under Orchard's data (the backup's bar
  first), then writes Amazon's old boot chain from Amazon's own update,
  Orchard's LK payload, the boot image (with the stick's own Bluetooth and
  Wi-Fi addresses from its IDME, and its device tree for starting behind
  Amazon's TrustZone) and the install system behind their fake headers, and
  the system into `userdata` (its bar, then the finishing steps). Later
  kernel updates make the boot image again on the stick by themselves.
  Amazon's old boot chain is the one in Amazon's Fire OS 5.2.7.1 update (LK,
  TrustZone and preloader, read by range from Amazon's server, each checked
  by SHA-256), the old preloader written last as amonet does; where orchard's
  data names no update, Install stops with "Nothing was written to the Fire
  TV Stick." Untested on a stick: the only one here can't start from its
  storage.
- Picking Stable on "Choose a system" works even when Edge's newest build
  can't be fetched: switching the channel fetches that channel's system
  right away, and a failed download of a choice not taken yet no longer
  covers the list (Continue with that choice shows it, with Try again).
  A missing pointer to orchard's newest build falls back to the build
  used before, as offline does.
- The resize from Apple's restore ramdisk (experimental) works on an
  iPhone 6s (A9, iOS 15.3.1): on A7 to A9 the phone's storage showed up
  empty in the ramdisk, because the second boot stage still started the
  kernel in restore mode. `orchard resize --ramdisk` also no longer ends
  with a note about an app on the Home Screen; this route installs none.
  It no longer needs the device to tell its iOS version while iOS runs
  (a device already in DFU mode, one whose iOS doesn't start, or one that
  doesn't answer on USB): Apple's newest restore ramdisk for the model is
  started and reads the installed version from the system volume. Another
  version than the ramdisk's asks for DFU mode once more and goes on from
  that version's own ramdisk; nothing is written before.
  On A7, A8 and A8X the kernel keeps its restore mode: without it an
  iPad Air 2's storage was read-only and APFS refused the shrink (status
  49182 or 49165). On a device without the Secure Enclave's storage volume
  the volumes are mounted only to load their keys and taken off again
  before the shrink, as Apple's own update does.
  A refused shrink names the system error behind APFS's status and shows
  the device's last log lines, and the device's log is kept on the computer
  at that moment. `orchard devices` lists a device in the restore ramdisk
  as `ramdisk`.
  The small program that goes into the ramdisks of iOS 16 and later is
  about 1 KiB smaller compressed: some versions' ramdisks had no room for
  it ("the compressed probe takes 19512 bytes; the fork it goes into has
  19325").
- `orchard launch` (every route), `orchard install` and the installer and
  launcher windows start a device with orchard's newest dev build every
  time: they ask for it first (one small request; without a network they
  go on after about a second) and, when it is newer than the copy kept,
  download its Pongo, m1n1 and board data before using them. A fix published since the
  last start (such as a new m1n1) no longer waits for `orchard data update`
  or a second start. Without a network, the copy that worked last is used,
  with one line naming its build; a download that breaks off keeps that
  copy whole.
- An install into a disk file (`--disk`) goes only into that file: when the
  install system reads the device's own storage instead (its install tools
  predate installs into a disk file), the installer stops before planning
  and says a newer release of the system is needed. Before, it asked for a
  storage split that `--disk` doesn't need (#103).
- The resize from Apple's restore ramdisk (experimental) no longer makes an
  iPhone 6 Plus on iOS 12 restart while it looks at the storage: the phone's
  storage driver panics when one read of the disk is longer than it takes at
  once, so the disk is now read and written one block at a time.
- Starting an A12X/A12Z iPad from a usbliter8 board no longer stops on a
  Mac with "DFU start on a pwned boot ROM: … 0xe00002ed" when the patched
  iBSS does start.
- A start that is given up no longer keeps working on the device: when the
  installer, the launcher or `orchard install`/`orchard launch` move on
  from starting the device (it came back in iPadOS, the start failed, Back
  or Quit), gaster's entry into the boot ROM is stopped at once instead of
  running on against the restarted device for up to two minutes, where it
  disturbed the next DFU round.
- The ramdisk resize gets past its start on iOS 12 (seen on an iPhone 6
  Plus with iOS 12.5.8, where it stopped with "no folder that takes the
  program"): that ramdisk takes no files once it runs, so on iOS 12 to 15
  the whole program is in the ramdisk from the start and nothing is sent
  to it. On iOS before 13 the Secure Enclave's firmware is taken from the
  system volume, which has it there.
- After Enter (Start in the window) restarts a device from iOS into
  recovery mode, the DFU steps wait for Enter (Start) again before the
  countdown begins. The countdown used to start the moment the device
  reached recovery mode, before the steps could be read.
- On Linux the install script no longer offers to install usbmuxd, and
  `orchard setup` no longer counts it as missing: without it Orchard talks
  to devices running iOS itself. One thing less to install.
- On Linux without usbmuxd, Orchard talks to an iPad or iPhone running
  iOS by itself: nothing to install. It asks the device to trust this
  computer, and the USB rule now covers devices running iOS (asked once).
  Where usbmuxd is installed, it keeps being used.
- On Linux without usbmuxd, devices that fill the usbmux header's magic
  field differently (an iPhone 7 Plus on iOS 13.3) are understood: Orchard
  no longer drops their replies and times out waiting for lockdown (#395).
- Making room for Linux no longer waits before each resize step for iOS to
  stop writing to the disk. On a busy device that wait took up to 10
  minutes per step, so a split could take many hours, and on iOS 12 it
  crashed the storage helper (Resize APFS 0.6.4).
- The usbmuxd notice starts usbmuxd, or installs and starts it, with one
  press: "Start usbmuxd" in the window, `u` in the terminal. It asks for
  the administrator password, and the notice goes once usbmuxd answers.
- On Linux, starts from DFU mode work on computers where an iPad came
  back from the exploit with a garbled USB descriptor and then restarted
  into recovery mode (seen on A7 iPads, orchard#934): Orchard's USB rule
  now has the iPad's USB port enumerate its next stages with the kernel's
  old scheme, that port only. The installer asks once to update the rule.
  The run log says whether the port has it.
- A ramdisk resize that fails right after the ramdisk has started no longer
  ends with a bare error and the device left in the ramdisk: the program's
  log from the device is shown, kept in the logs folder, and the device
  restarts into iOS. A ramdisk whose folder for the program takes no files
  is named as that, with the system's reason.
- The ramdisk resize shrinks iPadOS in one go again, and shows APFS's own
  progress while it does, a percent that moves every second or so. Before,
  it shrank in steps only to have something to report, and each step cost
  time. It makes no pauses between steps, as the app's resize does for
  iPadOS's watchdog: in Apple's restore system there is none. A second
  Ctrl-C during it cancels the resize: iPadOS is put back at the size it
  had, and the device restarts.
- Edge is what the installer picks wherever nothing else was asked for
  (Stable only for a system that has nothing newer), and "Choose a system"
  has Omarchy A's Edge selected even when the list of systems comes in
  after the screen opened. On the Fire TV Stick: a stick whose eMMC Linux
  can't see stops with "The stick's storage doesn't answer: Linux finds no
  eMMC on it." instead of a bare read error. `orchard install --disk` on a
  stick that still runs the install system of an earlier attempt goes on
  with it (the disk is added there) instead of failing after 30 s, and the
  terminal no longer says "Linux is running" for it. "Linux is running" on
  the stick says to unplug it and plug it back in. A disk install that fails
  says "Nothing on the Fire TV Stick was changed." instead of naming a
  backup it never made. An install whose device turned out to take the 32-bit
  system (the Fire TV Stick) while the 64-bit one was already downloading
  no longer waits at "Still downloading" for good: the 32-bit one is
  downloaded in its place. A stick whose install system already took an
  earlier disk install's file is started again by the installer and the
  install goes on, instead of stopping without a word. An install into a disk
  file, on every device, ends as every install does: the installed system
  starts at once from the file, which `orchard install` serves on until the
  system shuts down (as `orchard launch --disk` does), instead of the device
  restarting into iPadOS or Fire OS; it asks no consent to erase the
  device's own system, which it doesn't touch. While the run restarts the
  stick itself, the terminal says "Restarting your Fire TV Stick" instead
  of asking to plug in an iPad.

## [0.4.21] - 2026-12-18

### Installer and launcher

- When an iPad or iPhone running iOS is connected and usbmuxd doesn't
  answer (stopped, or not installed), the installer and the launcher say
  so in the window and in the terminal, with the command that starts or
  installs it on this computer (and a Copy link in the window). Before, a
  stopped usbmuxd showed as "not responding, replug", and the log told
  everyone to install it even while it was only stopped between modes.
- Downloads from GitHub, above all the system image, use eight connections
  at once, so they are much faster when GitHub is slow: it limits each
  connection, not the computer. The same goes for `orchard update`, the
  published components `orchard build` reuses, and the installer on the
  device. The progress percent counts all of them, and a stopped download
  still goes on where it left off.
- A failed start says what got in its way, on Linux as on macOS: the
  program that has the device open is named in the window and the terminal
  (with the offer to quit it), and when checkra1n, palera1n or gaster could
  not take the device ("Resource busy") the error names who had it, or how
  to find out when it runs under another account. A busy serial port names
  its holder too.
- Causes that were dropped now reach the run log: the SSH connection error
  on the checkra1n route, an SSH step that timed out, checkra1n's own last
  error, the device helpers' logs before they are removed, why a WSL
  attach failed, the USB controller and hubs on macOS, and gaster's errors
  in runs with keybags (hex values withheld). On Linux the install script
  shows why the window did not open, the "stays awake" note appears only
  when the computer really is kept awake, and an update that fails to
  restart says so.
- The install log says how long each download took and at what speed, and,
  with an install system that reports it, how the device spent its time
  writing the system image (reading back, writing, flushing). A slow install
  or download now shows where its time went.
- On A11 iPhones (iPhone 8, 8 Plus and X), read `PasswordProtected` over
  lockdown while iOS is running: when a passcode is set, prefer Dopamine
  (which keeps the passcode) where it fits, and refuse to start palera1n
  before DFU mode with clear guidance to turn off Face ID / Touch ID &
  Passcode (and, on iOS 16 and later, that no passcode may have been set
  since the last restore) in both the command line and graphical installer
  (#129).
- On the checkra1n route (iOS 12 to 14), wait for the device to be unlocked
  once after checkra1n starts iOS before copying the helper onto `/private/var`.
  Before, a device with a passcode failed immediately with
  `Copying orchard-companion failed on the device: cat: stdout: Operation not permitted`
  before there was time to unlock it at the Lock Screen (#277).

## [0.4.20] - 2026-12-16

### Command line

- `orchard kernel add` without `--initrd` makes the development kernel an
  initrd of its own: the system's, with the root's storage modules and the
  USB modules taken from the kernel's `--modules`. Before, it reused the
  system's initrd, whose modules fit only the system's own kernel, so a
  kernel whose root driver is a module (nvme-apple, as on the iPad Pro
  10.5-inch) never found its root and stayed on the boot splash. A kernel
  without that driver is refused, naming it. `orchard kernel list` now asks
  for the sudo password at a terminal instead of failing.

- `orchard install` and `orchard launch` stop at once when another orchard
  already has the device, and say so on screen with who has it (its process
  number and command) and to wait for it to finish or stop it. Before, this
  went only to the run log, and the run went on to restart the device into
  recovery mode and show the DFU steps, which could only fail.
- `orchard install`, `orchard launch`, `orchard run` and `orchard dfu enter`
  never restart a device into recovery mode by themselves any more: the DFU
  steps show, and the restart goes out only after Enter (or once with
  `orchard install --yes`). A device put into DFU mode by hand meanwhile is
  taken. Without a terminal the run waits for DFU mode by hand. Before, the
  restart went out a moment after the steps appeared, before anyone could
  put the device into DFU mode themselves.

### Installer and launcher

- The installer and launcher restart a device into recovery mode only when
  a button for it is pressed (Continue, Skip, Start, Try again). A start
  that didn't work, or the device showing up in iPadOS again during a round,
  no longer restarts it by itself: "Put your iPad in DFU mode" waits for
  Start, and a device put into DFU mode by hand meanwhile is taken. That one
  Start also begins the guided steps once the device is in recovery mode.
- "Skip recovery" in the Options of every screen whose button restarts the
  device into recovery mode ("Next, make room", "Found your iPad", "Your
  iPad is ready", "Erase iPadOS", Try again, and the launcher's): that button then shows
  how to put the device into DFU mode with its buttons straight from iPadOS
  instead (a device on the usbliter8 path waits for pwned DFU mode as
  before). The choice holds for that screen only.
- A device that another orchard already has is listed as in use, as one in
  DFU mode already was, and nothing is done to it until that orchard lets go;
  before, the installer and launcher took it up and restarted it into
  recovery mode anyway.
- On 32-bit iPads and iPhones a Linux partition that iOS stored in several
  pieces on the flash is now a place to install into, instead of an error
  asking to delete and recreate it in one piece: the root goes into its
  pieces, and the boot partition into a run of them that lies in one piece.
  This needs a device kernel that writes such partitions (OrchardLinux/linux#333).
- The installer's download percentage now keeps moving instead of freezing
  until the window redraws.
- iOS and iPadOS can be resized without starting them and without a
  jailbreak, on A7 to A10 devices with iOS 12 or later: the new `ramdisk`
  route starts Apple's own restore system from DFU mode and shrinks iOS from
  there. It is experimental and taken only when chosen, in the installer's
  options or with `orchard install --ramdisk`; `orchard resize
  --ramdisk` does the resize alone, with the size asked for or given with
  `--size`.
  The resize runs on the device by itself and reports as it goes. A run
  that ends meanwhile, or a pulled cable, doesn't stop it: started again,
  the installer and `orchard resize --ramdisk` find the device still in
  Apple's restore system and go on there. Ctrl-C during the resize asks once
  more before it quits.
- In the terminal, the split's size is chosen on a bar: the storage is shown
  as one bar with a line for each part of it (what iPadOS uses and has free,
  and each partition after it with its file system), and the new split on a
  second bar whose handle the arrow keys move; a size can still be typed.
- The terminal installer lays itself out for the terminal's width: text
  wraps at words and keeps its indent, bars and lists shrink or stack, and a
  line that is redrawn never wraps. Before, long lines were left to the
  terminal, which broke them in the middle of words. A notice such as
  "… is using your iPad" is said once, not at every step.

## [0.4.19] - 2026-12-15

### Command line

- `orchard install`, `launch` and `run` start iPads and iPhones that support
  it through iBSS by default; `--palera1n` and `--checkra1n` still choose
  those, and `--help` names the default.
- `orchard launch` without `--ecid` or `--location` follows its device as
  `orchard install` does: when the device comes back at another USB port
  (kDFU from iOS, a restart), the launch goes on there instead of waiting at
  the old port until the kDFU timeout. `--location` still pins a USB port.
- `orchard launch --disk` keeps the bytes of a disk request that arrived
  before a pause on the cable, so a device that sends its requests in small
  pieces (Orchard's disk program on devices with little memory, orchard#870)
  doesn't lose its session when one piece comes late.
- Firmware files already prepared for a device are kept when they match the
  recipe: an install no longer reads the camera's tuning files out of the
  iPadOS download again every time (minutes on an iPad Air 2, tools#341),
  and a connection that drops while reading them is tried again instead of
  ending the install with "not a dyld shared cache".

### Installer and launcher

- iPads and iPhones that support it now start through iBSS by default;
  checkra1n and palera1n stay available in Options. Options lists the
  default first, highlighted, and names the system it starts ("Start
  Omarchy A with").
- Installs accept Orchard's keyboard and pairing commands and ALSA speaker
  settings in the platform layer.
- Choosing another channel of the system (Stable or Edge) while its
  kernel package was still downloading no longer leaves Create your
  account on "Still downloading Omarchy A." for good: the kernel package
  is downloaded again for the new channel.
- When the storage split's helper can't tell how the device's storage is
  laid out, the installer says why after a minute instead of waiting for
  good; and the split now finds tvOS's system on an Apple TV HD with tvOS
  26 (orchard#892).
- With checkra1n 0.1337 (the start on A7 devices), Details shows
  checkra1n's messages and the step it is at ("Setting up the exploit")
  instead of its source file lines and "Waiting", and a failed start names
  checkra1n's error (orchard#54).
- On A7 devices (iPhone 5s, iPad Air, iPad mini 2 and 3), a gaster start
  whose patch the boot ROM doesn't run no longer drops the device into
  recovery mode: gaster resets it again, and if that doesn't help it stops
  with the device still in DFU mode, and the error says to enter DFU mode
  again, with the cable straight into the computer (orchard#895).
- Details' Copy names the launcher in the launcher, leaves out "the system"
  where no system was chosen, and lists the start's lines under the tool
  that ran (gaster and the patched iBSS, checkra1n, palera1n) instead of
  always "palera1n".

## [0.4.18] - 2026-12-15

### Command line

- `orchard install` offers the whole iPad (the installer's "Use the whole
  iPad instead"): press y at the split, then type yes to erase iPadOS.
  Where iPadOS can't spare enough, it asks that instead of stopping.
- `orchard launch` starts an A7 to A11 device it finds in recovery mode
  with the ibss route by itself, so a device whose iPadOS was erased starts
  without choosing a route.
- When there isn't enough room outside iPadOS, `orchard install` says how
  much the system needs and how much there is, and how to make that room,
  instead of only "Your iPad's storage isn't split yet". On a 32-bit iPad
  or iPhone that is one Linux partition made right after shrinking Data,
  not free space: iOS takes free space back into Data when it restarts.
  The run log records the disk as the install system found it.
- On iOS 12 to 14, a system snapshot that one quick look at the storage
  couldn't read ("Volume … has no entry in the container object map") is
  offered for removal again instead of being kept: the split no longer
  offers 0 GB because of it (orchard#450). Whether it may go is decided by
  the careful read right before it is removed, as before (Resize APFS
  0.6.2).
- Linux: `orchard setup usb` installs its rule as
  `/etc/udev/rules.d/60-orchard-installer.rules` (the old
  `70-orchard-installer.rules` is removed) and keeps libmtp's mtp-probe off
  the device. checkra1n no longer stops with EACCES at "issuing DFU abort"
  on computers where that probe kept the device from the user's account
  when it came back (orchard#450); no `setcap` on checkra1n is needed.
  `orchard install` asks to install the new rule once.
- On a 32-bit iPad or iPhone whose Linux partition iOS grew over chunks
  in several places, `orchard install` no longer stops with only "there is
  no room for a system outside iPadOS": it names the partition, says Linux
  can use a partition only in one piece, and how to make it again in one
  piece.

### Installer and launcher

- "Use the whole iPad instead" on every split screen of an A7 to A13
  device, for devices too small for both systems such as 16 GB iPads: after
  "Use the whole iPad?" with its own backup approval and "Erase iPadOS", the
  install goes on as after a split (on A12 and A13 through the usbliter8
  board, untested there), iPadOS's partitions are deleted (the partition
  table stays) and the system gets the whole disk. Needs a system whose
  install tools can erase (orchard's install system with the `erase`
  feature); with older ones the install stops before anything is written.
- The launcher starts an A7 to A11 device it finds in recovery mode, as a
  device without iPadOS always comes up, with the ibss route by itself; the
  way there is the one after "Your iPad is ready".

## [0.4.17] - 2026-12-14

### Command line

- `orchard launch --disk` starts a new session when the device asks for
  one, so a system whose disk session got stuck carries on instead of
  hanging (orchard#870); after a session lost on a write, the next one
  starts cleanly.
- A system that has no version for the device's kind of chip says so
  before anything is downloaded: on a 32-bit iPhone or iPad, "Which
  system?" shows it muted as "64-bit only" and won't take it (with the mark
  on it, its reason stands in the hint's place), and `orchard install NAME`
  stops with the reason.
- install.sh names Minimal Alpine by its id, `alpine`, in its hint
  (`orchard install alpine`).
- `orchard launch` puts a jailbroken 32-bit device into kDFU by itself, as
  install does.
- Installing onto an iPad's existing LwVM Linux partition no longer fails
  with "the minimum root size is not LwVM-block aligned".

### Installer and launcher

- A Fedora root (a release with `base = "rpm"`) gets Orchard's kernel as its
  own rpm package, from the Orchard dnf repository, so its ordinary dnf
  upgrade keeps the kernel current.
- On a 32-bit device, a system without a 32-bit version is listed muted on
  "Choose a system" as "64-bit only" and can't be chosen; a link to such a
  system stops on that device with the reason instead of installing.

## [0.4.16] - 2026-12-14

### Command line

- The 2020 iPad Pros are named with their A12Z chip, not A12X.
- `orchard install` without a system asks which one, from Orchard's list:
  a list to choose from with the arrow keys and Enter, as the version
  question now is too. Without a terminal, or with `--json` or `--yes`, it
  stops and names the systems it takes.

### Installer and launcher

- The app lists Minimal Linux by its name, Minimal Alpine.
- The storage split no longer writes anything on the iPad in the moment
  the shrink starts, a trigger for iPadOS restarting mid-shrink
  (omarchy-a#113).
- A system can change its name in Orchard's list: its former name still
  finds it.

## [0.4.15] - 2026-12-14

### Command line

- Linux: `ORCHARD_FASTCHARGE_OFF=1 orchard setup usb` makes Orchard's USB
  rule take the kernel's fast-charge driver off a device in DFU or recovery
  mode, to try on a computer where starts fail with that driver on the
  device (tools#125, #151, #275, #291). Off unless asked for.
- The 2020 iPad Pros (A12Z) get their touch and SuperSpeed USB firmware:
  the tool now converts touch firmware whose start-up waits on the
  controller and carries tap-to-wake calibration (the iPad Pro 3's as
  well; n0mahd), and makes the USB-C PHY's SRAM patch from the iPadOS
  kernel, without which their USB-C port runs at USB 2 speed only (from
  Paul Praschl's port).
- A Debian root (a release with `base = "dpkg"`) gets orchard's kernel as
  its own Debian package, from the Orchard apt repository, so its ordinary
  apt upgrade keeps the kernel current.
- Linux: on computers where gaster's setup never got a byte out before its
  abort ("before the abort 0 to 0 bytes went out", for as long as it ran),
  the wait before the abort now goes up by itself until bytes go out
  (worker 0.1.5; orchard#236, #412).
- A start by the iBSS route no longer ends with "DFU reset: failed to reset
  device (errno 22)" when the device has already left for its new DFU
  session after the clear (photonxor, orchard#236), nor, on a Mac, with
  "not responding" (0xe00002ed) after the iBSS was sent, when the iBSS
  turns out to be running (tools#264, orchard#711).
- A device another program has open: the error names the program on a Mac,
  as "Google Chrome (pid 812)", so it is clear what to close (orchard#643).
- Every run log starts with the computer's CPU and system and, on Linux,
  the USB controller and hubs on the way to the device, so a pasted log
  says what it ran on.
- Where a start has to run as root on Linux, the hint gives the whole
  command: sudo does not find `orchard` by its name (trond72, tools#275).
- Installs on the iPad 2, iPad 3, iPad mini 1 and iPhone 5 no longer stop
  at "compressed, so it can't be read at random": the firmware of these
  boards is read straight from Apple's iOS 8 or 9 restore file, about 50 MB
  of 1.8 GB for an iPad, with the keys the board data publishes. `orchard fw
  ls`, `cat` and `build` read these images too (tools#306 with orchard#833).
- `orchard launch --disk` on a 32-bit device (iPad 2, iPad 3, iPad mini 1,
  iPhone 5) brings up the USB disk: it uses the device's own 32-bit install
  tools from the configured Orchard build (tlconde, tools#301).

### Installer and launcher

- One repository can hold several systems: an entry of orchard's list with
  a tag prefix (`tags = "debian-v"`) installs that system's newest release
  whose tag starts with it, so Minimal Debian can be offered next to Minimal
  Alpine from the same repository.
- After choosing another system, the installer's screens name that system,
  not Omarchy A (minimal-linux#22).
- On a Mac, a program that has the iPhone or iPad open (a browser, another
  flashing tool) is named on "Found your iPad", with a link that quits it.
  Nothing waits for it and Continue works as before; the terminal installer
  names it too (orchard#643).
- An installed system records which kernel package it got, next to its
  release.
- Apple TV HD: the storage split works on tvOS 14 and later, whose disk has
  a second, small APFS partition for Apple's recovery system; it stays
  untouched (orchard#820).

## [0.4.14] - 2026-12-14

### Command line

- **Boot Test** (`orchard boot-test`): a window that runs a boot chain by
  hand, one step at a time (gaster's, or Pongo's with palera1n 3 or 2.4 or
  checkra1n 0.12 or 0.1337), and writes every press and everything USB shows
  into one saved log. For finding out where a setup fails; the installer is
  unchanged (tools#297, tools#299).
- `--disk` sends in pieces a 32-bit device's USB can take, when the device
  asks for them (tlconde, tools#295 with orchard#819).
- A device put into DFU mode by hand where the installer would restart it
  into recovery mode ("Next, make room", after the split, after a failed
  install) is taken from there: the round goes on without the restart into
  recovery mode, in the apps and in the terminal (brkosebay, tools#165).
- Installing no longer fails now and then with "the device answered before the
  transfer ended" after a file had arrived completely.
- When a device drops off USB more than once during a start, the installer
  asks to reconnect the cable each time, not only the first: also when
  PongoOS was sent but never shows up on USB (SeanPedersen, orchard#686).
- `orchard launch` continues from a device already in PongoOS instead of
  asking for a restart and a new DFU round (ricktav reported it, tools#164).
- `orchard kernel add` works on systems from older installers, can take the
  device password without a terminal (`--password-file`), says why when
  sudo refuses, and writes boot entries m1n1 lists (the device tree keeps
  the board's file name) under a short title (`Omarchy A dev-flip2`).
- `orchard launch --entry` on a device running its installed system
  restarts it straight into recovery mode instead of iOS, saving a round.
  Where that can't be done it says why, shows the button steps and goes
  on as soon as the device is in recovery or DFU mode.
- A plain `orchard launch` starts the default system without a menu; the
  list shows only with `--list` or where no entry is the default. Its rows
  name each system once, a dev kernel's by its own word ("Omarchy A
  dev-flip2"), in aligned columns that fit the terminal instead of wrapping.

### Installer and launcher

- Opened (or reopened) while the device already runs the install system,
  the installer asks which system to install before the account step.
  It used to wait there for good on "Still downloading the system", with
  nothing downloading (tools#305).
- The split no longer makes iPads restart while shrinking iPadOS: it waits
  until iPadOS has finished its startup writes and keeps its own helper off
  the disk during each step (ricktav, jannyg for the logs and tests).

- After the installer removes iOS's system snapshot (orig-fs), it no longer
  goes on reporting it as present: the split shows the space iOS really
  holds, and where there still isn't enough room it says to delete apps or
  files instead of blaming the snapshot (li0nic, orchard#618).

## [0.4.13] - 2026-12-11

### Command line

- `orchard install` gives a system the space its release says it needs
  instead of a fixed 10 GB: Omarchy A installs from about 7 GB, so a 16 GB
  iPad with 8 GB to spare can take it. Below the release's recommended size
  (16 GB for Omarchy A) the split asks "This is less than the recommended
  16 GB … Install anyway? (y/N)"; `--yes` answers it. A release that states
  nothing still needs 10 GB. A new boot partition is 512 MiB instead of
  1 GiB, which leaves the system half a gigabyte more; one that is there is
  kept.

- Mesa developers build an image with their own Mesa the way kernel
  developers do: `orchard build` in a Mesa checkout builds Omarchy A for
  the chosen board with that Mesa, and `orchard build --mesa DIR` (or
  `mesa` in `orchard.local.toml`) does it from a distribution checkout.
  Mesa's build stays in the tree, in `.orchard-out/`, so after an edit
  only the changed files compile instead of all of Mesa. No other
  checkout is needed: without an Omarchy A or packages checkout beside the
  tree, orchard keeps one of each in its cache. `orchard build` in a
  kernel tree likewise builds the board's kernel from it, as `--kernel .`
  does. The output says which tree it picked up, and `--explain` shows it.
- `orchard dfu enter` on an A12 or A13 phone running Linux restarts it into
  recovery mode, as on every other board, instead of waiting without a word
  for pwned DFU mode. Where the phone refuses the restart, it says why and
  shows the buttons.
- An install started with `sudo` (on Linux, where checkra1n or palera1n can
  need it) also imports the SSH keys of the user who ran `sudo`, so plain
  `ssh` as that user signs in, not only as root.
- Apple TV 4K (2nd generation): Orchard can patch the iBSS of tvOS 27.2.1
  and 26.5 for the ibss route its board data asks for. Before, it refused
  every iBSS this Apple TV has. tvOS 26.6 is still refused.

### Installer and launcher

- The installer app and the iPhone and iPad app also give a system the space
  its release needs instead of a fixed 10 GB, so Omarchy A fits on a 16 GB
  iPad with 8 GB to spare; a split below its recommended size goes ahead.

## [0.4.12] - 2026-12-11

### Command line

- Firmware recipes can take camera set-files from the A7 iPads and minis
  and the iPhone 6 and 6 Plus, whose iOS 12 keeps them in one dyld cache
  of 1.27 GB: the tool now reads a dyld cache in parts, only where the
  camera code and its set-files are, about 4 MB of the restore image
  instead of the whole cache. The iOS 15 caches of the A8X and A9 boards
  are read the same way when they aren't cached yet: the iPad Air 2's
  firmware takes 66 MB, where its caches alone were 750 MB. `orchard fw
  build` says how much it downloaded.
- Firmware recipes can take the firmware of Apple's VXD390 H.264 video
  decoder from a decoded 32-bit kernelcache
  (`vxd390-firmware-from-kernelcache@1`), for the iPhone 5. Any board
  whose AppleVXD390 firmware has the same layout can use it.

### Installer and launcher

- When the iPad restarts while iPadOS is shrinking for the storage split, the
  installer no longer waits forever: it finds the iPad back in iPadOS without
  its helper, says so ("Next, finish the split"), gets the helper going again
  by the way that works for that iPad (through DFU mode with palera1n or
  checkra1n, or by opening the Orchard Installer app with Dopamine or
  Amethyst, A12 and A13 included) and continues at the size the user
  approved, without asking again. After two restarts at the same point it
  stops and says so; where 10 GB or more are already free it offers to
  install Omarchy A in that space. The iPad keeps the record of the split
  (any computer sees the same), and its panic reports go into the run log.
  The terminal installer does the same.
- The terminal installer says why a split was refused and asks again,
  instead of waiting without a word. An iPad restarted after "Restart your
  iPad, then try again" is found again instead of the split screen waiting
  for it, an iPad whose split is still running is never sent into recovery
  mode when the installer is opened again (checkra1n), and a helper that
  starts a second time in one run gets its storage shown.

## [0.4.11] - 2026-12-11

### Installer and launcher

- Installs no longer hang when a file ends exactly on a USB packet
  boundary (about one file in 512, such as the iPad Pro 12.9-inch's
  firmware archive): the installer now ends such a message with a
  zero-length packet, so the device takes it at once.

## [0.4.10] - 2026-12-11

### Command line

- A board that enters kDFU from its own jailbroken iOS (the iPhone 5)
  is taken there by the installer and the launcher: kloader over SSH,
  then the ibss route, asking for iOS's root password where no key
  signs in. Orchard carries the kloader executable; the user only needs a
  supported jailbreak with OpenSSH (`--ios-key`, `--ios-password-file`,
  `--no-kloader`; `--kloader` overrides the embedded build).
- With more than one Apple device on USB and none named, `orchard launch`
  lists them (in iOS, DFU mode, recovery, Pongo, m1n1 or a running system)
  and stops with exit code 5 without touching or locking any. Before, it
  could take one phone out of iOS and hold another device's port while
  another orchard used it. Name the device with `--ecid` or `--location`.
- `--ecid` also takes the decimal number `ideviceinfo` prints.
- A launch goes on from where the device is: from m1n1's proxy it starts
  the entry, and with the installed system running a plain launch is done.
  Where it can't go on, it restarts the device into its own system instead
  of waiting for it, and entries that can't start are each named with
  their problem instead of "Nothing to start". An install from m1n1's
  proxy or a running system also restarts the device into iOS first.
- On the iPhone 5, a launch sends a 32-bit m1n1 that starts its installed
  system (the release's, kept for that device), chosen while the phone is
  still in iOS.
- `orchard kernel add`, `remove` and `list` put a development kernel and
  its modules next to an installed system's own, as an extra boot entry
  that `orchard launch --entry` starts; the system's own entries stay the
  default.
- `orchard install --install-tools checkout` builds the install system's
  tools (the boot hook, the USB receiver, `install_device.py`) from an
  orchard checkout, so a change to them can be tried on a device before it
  merges. It is the default when `--kernel` is given and the board data is
  an orchard git checkout. It never falls back to the published tools when
  its build fails, and every run says which install tools it uses.

### Installer and launcher

- The "Not enough free space" screen shows the space Omarchy A needs again,
  in a red box at the end of the storage bar, instead of a clipped "GB"
  past the bar's end.
- The system snapshot box reads "A system snapshot holds at least X GB"
  where the space was counted (otherwise "A system snapshot holds space"),
  in the apps and the terminal installer alike.
- A locally built 32-bit release (one whose index lists only its 32-bit
  system) installs on the 32-bit boards instead of failing with "this
  release has no system for the 32-bit boards". A 64-bit-only release is
  still refused on those boards with that message.

## [0.4.9] - 2026-12-10

### Installer and launcher

- A device plugged back into another port of the computer after the
  exploit (as the "Reconnect the cable" hint invites) is found there: the
  installer and launcher follow it instead of failing with "Pongo did not
  appear on USB". They do so only when nothing is left at the old port and
  it is the one Apple device in the mode they wait for, with its own ECID
  where it reports one; the install system still has to name the device by
  its ECID before anything is written.

## [0.4.8] - 2026-12-10

### Installer and launcher

- On iPadOS 12 to 14, the split screens show the system snapshot box with
  Remove (or Restart and remove) whenever the iPad reports a system
  snapshot. A full iPad (such as a 16 GB iPad Air with 15 GB used) could
  get "APFS can't shrink iPadOS below 16 GB right now … Resize APFS (orchard
  resize) shows what holds it" instead, because the installer hid the
  snapshot when its estimates disagreed. The box names only a number the
  iPad measured (the space only the snapshot uses), no longer promises how
  much iPadOS can give once it is gone (the iPad measures that after the
  removal), and the bar no longer shows a "GB held" part worked out from
  other numbers. A snapshot that can't be removed is shown with the reason.
  Without a snapshot, a full iPad is asked to delete apps or files, in the
  app and in `orchard install`; nothing points to `orchard resize`.

## [0.4.7] - 2026-12-10

### Command line

- When its error output or standard output is already closed (as by ssh
  through `orchard net-proxy`), `orchard` still ends with the error's own
  exit status (7 for a connection timeout), with `--json` too.

### Installer and launcher

- While iPadOS (or iOS) shrinks for the split, the installer shows how far
  it has got: a bar with the part already released and the step running
  now, how many GB of how many are released and the percent, in the app, in
  `orchard install` and in the installer app on the device itself. The app
  also says when the device last confirmed the split and how long it has
  run, from the device's own record, and the guess "This can take around 30
  minutes." is gone.

## [0.4.6] - 2026-12-10

### Installer and launcher

- On a Mac, installing on a device with iOS 12 or 13 no longer stops at
  macOS saying "xtool" is damaged or can't be verified: xtool is unpacked
  with its app intact, as its developer signed and notarized it, and the
  tools Orchard downloads and checks itself (xtool, palera1n, checkra1n)
  no longer carry macOS's quarantine flag, which made Gatekeeper refuse
  them when the Orchard app was downloaded with a browser.
- A finished install on an iPhone 5 (and the other 32-bit devices) no
  longer ends with "failed" right after the system says it is starting.

## [0.4.5] - 2026-12-09

### Command line

- A crash now leaves its message and stack in the run log (or in
  `~/Library/Logs/Orchard/orchard.log`, `$XDG_STATE_HOME/orchard/orchard.log`
  where no run log is started) before the program ends, and the reason an
  install failed is in the run log too.

### Installer and launcher

- The window no longer closes by itself when the account step gives way to
  another screen (an install that failed, the iPad back in DFU mode): the
  account form vanished while it was still fading out, and Orchard aborted.
- In DFU mode, Found your iPad offers Start (the system installed on it,
  straight away) and Install a new system, with Options, in place of
  Continue alone.
- Reopened with no system chosen yet (after a crash, say), an install from
  DFU mode asks Choose a system first, in place of failing at once with "No
  system is chosen to install" every time Start was pressed.
- A round into DFU mode for the install, from Linux, says the iPad can go
  straight into DFU mode with its buttons, not only restart normally first.
- Quitting (⌘Q, the close button, the menu) waits while a start is being
  handed to the iPad (Starting the installed system, the install system's
  or iPadOS's start), as during an install: quitting there left the iPad
  stuck halfway.

## [0.4.4] - 2026-12-09

### Command line

- `orchard build` makes a kernel's configuration from the kernel's own
  defconfig, as orchard's builds now do (orchard#730), and still takes
  orchard's published kernels both from dev builds made that way and from
  older ones that keep a config copy.
- The Apple TV's DFU steps are its own: on the Apple TV HD, hold Menu and
  Play/Pause on the Siri Remote while Orchard restarts it from recovery
  mode, and keep holding about 8 s; the Apple TV 4K (1st generation) needs
  no buttons, Orchard restarts it and its diagnostics cable brings it back
  in DFU mode (press the cable's button, if it has one). Where tvOS can't
  be reached, the 4K's steps are to unplug the power cord and plug it back
  in. Before, both were told to hold Home and Power, which they don't have.

### Installer and launcher

- The Apple TV is drawn as itself: the box with the Siri Remote (Apple TV
  HD), or the box with the diagnostics cable and the power cord (Apple TV
  4K), with the remote's buttons, the cable or the power cord lit in the
  steps that use them, and red outlines when something went wrong, in place
  of an iPad.
- The Apple TV's DFU steps, as on the command line: Start, then hold Menu
  and Play/Pause 2 s and keep holding until the window changes (Apple TV
  HD), or press the cable's button, if it has one, and wait (Apple TV 4K);
  the 4K's power cord steps where tvOS can't be reached.
- The installer's app on the Apple TV has its own layered tvOS icon, the
  pear with its wink, in place of a blank one.
- The window shows when an update is downloading and offers Restart to
  update (disabled while an install or start can't be interrupted).
- After an install or an update on macOS, Finder and the Dock show
  Orchard's new icon straight away instead of the old cached one.

## [0.4.3] - 2026-12-09

### Command line

- Firmware recipes can add the placeholder Wi-Fi address to a text NVRAM
  that has none (`nvram-add-macaddr@1`), for the iPad 2's BCM4329, whose
  firmware never brings Wi-Fi up without it.
- An Apple TV is called an Apple TV, with tvOS, no longer an iPad, and its
  `ssh` name is `appletv`; the lines about unlocking it are left out, as it
  has no Lock Screen (tools#226).
- "Nightly" is now "dev": `orchard update --dev` and `install.sh --dev`
  take the newest build of main (the release `dev`). Builds and the app's
  dev and edge channels find the newest builds of orchard and of each
  system through their `dev` releases.
- Installing on the 32-bit boards over the m1n1 route: the installer sends
  its data in frames the 32-bit USB controller takes and keeps the session
  alive, checks the device by the ECID on its USB connection, and plans the
  LwVM split byte for byte before anything is written.

### Installer and launcher

- The Apple TV 4K (J105a) starts tvOS with the installer's helper, so the
  split install that keeps tvOS can run there (tools#226). The helper's boot
  image left out palera1n's Apple TV loader, which tvOS needs, and the TV
  stayed black; iPads are unchanged.
- An Apple TV is called an Apple TV in every text that names the device,
  with tvOS, no longer an iPad; the steps and notes about unlocking it are
  left out, as it has no Lock Screen (tools#226).
- During the split on the Apple TV, the TV shows the installer's own app with
  the iPad's screens ("Waiting for your computer" to "Done on your Apple TV"),
  sized for the TV, in place of palera1n's TV loader app.

## [0.4.2] - 2026-12-09

### Installer and launcher

- Systems can name their newest-build channel edge, as Omarchy A does: the
  Version switch shows "Edge", and `orchard install omarchy-a --channel edge`
  and `install.sh --channel edge` take it. dev keeps working as before.

## [0.4.1] - 2026-12-09

### Command line

- "Reconnect the cable" comes up after 15 seconds when the device doesn't
  come back after the exploit, on every computer, instead of after about
  30 seconds; on Linux it no longer waits for the USB port resets to give up
  first (orchard#686).
- An iPod touch is called an iPod touch, no longer an iPad (tools#202).
- On Linux, the USB permission rule installs from the password dialog again:
  the dialog could not read the file the installer had prepared for it
  (orchard#510).
- iPhone 6 Plus and other A8 phones on iOS 12 no longer restart right after
  `orchard install`'s helper starts on the checkra1n route (tools#204): the
  helper's storage check reads the disk through iOS's cache again, and reads
  it directly only once, right before orig-fs is removed.
- A device that drops off USB and comes back in the same mode faster than
  Orchard looks (seen behind a USB 2.0 hub) no longer makes a start time out
  after the upload (tools#212).
- On Linux, `orchard ssh` and the other commands reach an installed system
  even when udev renamed its USB network interface after Orchard found it
  (tools#210).

### Installer and launcher

- "Reconnect the cable" comes up after 15 seconds when the device doesn't
  come back after the exploit, and the split's "The connection stopped"
  after 15 seconds instead of 20 (orchard#686).
- An iPod touch is called an iPod touch in every text that names the
  device, no longer an iPad (tools#202).
- On Linux, the USB permission rule installs from the password dialog again
  (orchard#510).
- iPhone 6 Plus and other A8 phones on iOS 12 no longer restart right after
  the helper starts on the checkra1n route (tools#204).
- A device that drops off USB and comes back in the same mode faster than
  Orchard looks (seen behind a USB 2.0 hub) no longer makes a start time out
  after the upload (tools#212).

## [0.4.0] - 2026-12-08

### Command line

- `orchard build` takes orchard's recipes from the newest build's own source
  (`orchard-source.tar.gz`), so it reuses that build's kernel and m1n1 instead
  of compiling them: a dev build's source names the kernel and m1n1 it built.
- `orchard install --orchard dev|latest|v0.3.25` chooses which build of
  orchard the device gets: its kernel, boot files, board data and install
  tools, all from that one build. dev, the default, is the newest dev build
  (every change merged into orchard, linux and m1n1), and the device keeps
  following the dev builds with its updates; latest follows the releases.
  The installed system gets that build's kernel package, on Alpine-based
  systems too, so its kernel updates with the system. `ORCHARD_VERSION`
  sets it without the flag.

- `orchard dfu enter` now takes a device running Orchard Linux (a RAM
  payload or an installed system) into DFU mode, instead of ending at "Linux
  is running": it restarts the device into recovery mode and guides it on
  from there with the short button steps, as from iOS. Where it can't
  restart it (an installed system that this computer can't sign in to, or
  whose sudo asks for a password), it shows the full button steps. `orchard
  run` does the same.
- `ssh` through `orchard net-proxy` no longer leaves a crash report when the
  device can't be reached: the proxy ends with its error status instead of
  aborting because ssh had already closed its error output.
- Firmware recipes can make the iPhone 8 Plus's camera set-files and video
  encoder firmware: a recipe input may be a range of a system file in
  another restore image, of which only the blocks that hold it are
  downloaded, and `ave2-firmware-from-kernelcache@1` reads kernelcaches
  that have AppleAVE2 merged into the kernel.

### Installer and launcher

- Orchard has a new icon: the winking pear, light on dark (installer-app.pen's
  "App icon nouveau"), on macOS, in Linux menus, and on the iPad and iPhone
  for the in-app installer and the storage companion.
- Orchard asks what you want once it finds your device: Install, or Start a
  system. Install leads to "Choose a system", the systems orchard lists
  (Omarchy A, Minimal Linux) with a Stable or Dev switch where a system
  has both, then to making room as before; a distribution's install link
  opens with its system chosen. Start a system starts what is installed,
  and leads into installing when nothing is. In DFU mode, Continue starts
  what is installed.
  Each channel of a system brings the orchard its devices follow (orchard's
  dev builds or its releases), as orchard's list says; a system's first
  channel is fetched ahead while you decide, and choosing another stops what
  only the first one needed (it resumes if you come back). `orchard install NAME [--channel stable|dev]` (the channel asked where a system has both)
  does the same on the terminal.
- DFU mode's notes (the Mac asking to restore the device, why a start
  didn't work) sit right under the device's line instead of far apart.
- The installer, the launcher and the command line are one app, Orchard:
  one download, which updates itself. `curl -fsSL
  https://github.com/OrchardLinux/tools/releases/latest/download/install.sh | sh`
  puts Orchard.app into ~/Applications on macOS (and `orchard` on PATH,
  leading into it), or on Linux with a display the `orchard` program with a
  menu entry; `orchard app` opens its window. A distribution's install.sh
  installs the same app and opens it to install that system. The window
  looks for a newer release when it opens and takes it for its next start,
  and `orchard update` replaces the whole app. The separate "Install
  <system>" and "Orchard Installer" apps and `orchard-launcher` that earlier
  installs left are removed. `--cli`, and Linux without a display, install
  the command line on its own, as before.
- A new install always gets the newest kernel of Orchard's dev builds,
  instead of the one the distribution release was built with, and the
  launcher starts devices with the dev builds' Pongo and m1n1.
- Starting an installed system no longer ends at "Nothing to start" when
  the device's storage answers late: the launcher reads it a second time
  before saying nothing is installed, and the run log lists what it found.
- On Linux, quitting the installer no longer ends in a crash report with
  NVIDIA's graphics driver: the app closed itself from a background thread
  while its window was still drawing (orchard#413).
- On macOS, Orchard now comes as one app for Apple silicon Macs and one for
  Intel Macs instead of one for both, each about half the download;
  install.sh and the app's own updates take the one for your Mac. Apps
  installed before this update themselves as before.
- Orchard is about 4.5 MB smaller (the Linux programs about half their size,
  the macOS command line about 8 MB): the iPad companion that resizes
  iPadOS is no longer built in. The first storage split downloads the
  companion this Orchard was built and tested with (about 4.5 MB), checks it
  against the checksum Orchard carries and keeps it in Orchard's cache.
- The installer window takes `--ecid` and `--location` like the command
  line, so you can name the device it works on before it starts. The
  checks for other connected devices still apply.

## [0.3.23] - 2026-12-07

### Command line

- Firmware recipes can take one file out of a ZIP archive inside the IPSW
  (`zip-member@1`), for the iPhone 6s and 6s Plus modem's boot loader in
  the baseband bundle.

### Installer and launcher

- Save log, on the screen after a failed step, now opens the folder the
  logs are really written to (`~/Library/Caches/orchard/logs` on a Mac,
  `~/.cache/orchard/logs` on Linux). It opened an empty temporary folder.

## [0.3.22] - 2026-12-07

### Installer and launcher

- On Linux, a device in DFU mode no longer drops off USB within seconds
  while the installer or launcher starts it. A checkra1n or palera1n from
  an earlier attempt was left running when the window was closed or a start
  was stopped, and took every device that entered DFU mode. Now every tool
  they start ends with the start or the window, and one left running by an
  older version is stopped before the next start (the run log says so).
- On Fedora 42 and later, starting palera1n no longer fails with "No such
  file or directory": it no longer needs the `script` program, which those
  systems don't install by default.

## [0.3.21] - 2026-12-07

### Command line

- `orchard` and the installer are about 26 MB smaller per architecture (`orchard-macos` from 68 MB to about 16 MB): the iPad companion inside them is now compressed, so `orchard update` on macOS works again from v0.3.20 and earlier.

### Installer and launcher

- On iPads and iPhones with iOS 12 to 14, removing the system snapshot
  (orig-fs) to make room is no longer refused because the storage was read
  while iOS was writing to it. When it is refused, the message says why:
  iOS runs from it, boots from it, would revert to it, or its details could
  not be read. The device's log lists every snapshot it found.
- On iOS 12 and 13 (the Amethyst route) the Storage access pages no longer
  tell you to reopen Orchard Installer within 20 seconds: that applies only
  where the screen restarts before access, which Amethyst never does.

## [0.3.20] - 2026-12-05

### Installer and launcher

- On iOS 12 the app on the iPad or iPhone shows its Storage access page as
  designed: its text was a column a few letters wide that pushed Continue
  off the screen. Every screen of the app on the device and of the in-app
  installer now fits every iPhone, iPod touch and iPad upright and on its
  side, scrolling where a screen is taller than the display.

## [0.3.19] - 2026-12-05

### Installer and launcher

- iPads and iPhones on iOS 12.0 to 13.7 can split their storage without DFU
  mode: the installer offers Amethyst, signs its helper app with your Apple
  ID through xtool and installs it. The device restarts once on the way;
  open Orchard Installer again when it is back. It is the first choice on
  those versions, ahead of checkra1n, and the only one on A12 and A13
  devices there.

### Command line

- `orchard install --access amethyst` takes the same route from the terminal.

## [0.3.18] - 2026-12-05

### Installer and launcher

- On a Mac, installing on an iPad mini 2 no longer stops early in DFU mode
  with "DFU clear status: unknown (error 0xe00002ed)": Orchard connects to
  it again, checks that it is ready and goes on (theChristopher16).

### Command line

- `orchard resize` no longer fails with "http status: 403" after many runs
  from one network: it finds the newest Resize APFS through the release page,
  not GitHub's API, which allows 60 lookups an hour.
- `orchard resize --amethyst` also works on iOS 12.0 and 12.1: Resize APFS
  0.5.1 brings the Swift runtime those versions lack.
- The iPhone 5's GPU firmware and its graphics event template now build from
  Apple's files, as the iPad mini 1's and iPad 2's do: the firmware build for
  the iPhone 5 used to stop without them (brkosebay).

## [0.3.17] - 2026-12-05

### Installer and launcher

- On iPadOS 12 to 14 the split no longer shows a system snapshot's space as
  used: an iPad with 11 GB in use used to read "32 GB used" and "can spare
  0 GB". The split screen and the terminal show what the snapshot holds and
  offer to remove it, whatever the room. Where iPadOS runs from it, the
  installer restarts the iPad without it, walks you through starting it
  again and then removes it (ionutm87).

- A long storage split finishes in one go: iOS no longer stops the
  phone's helper partway for using too much memory, which ended the split
  with "The previous worker returned after the helper restarted" until a
  smaller size for Linux was chosen (grierj).

- On Linux, running Orchard as root leaves the USB access rule for your
  regular account in place.

- With the device named (`--ecid`, `--location`), other devices on USB no
  longer hold the install or launch up: devices running m1n1 or Linux
  elsewhere don't count, and the ibss route and checkra1n's start of iOS
  go ahead beside them. checkra1n waits, and stops, while another device
  it could take is in DFU, recovery or Pongo mode (brkosebay).

- On Linux, ModemManager no longer probes the device's serial console or
  m1n1's port as a modem, which garbled logins and starts: Orchard's USB
  rule tells it to leave them alone. Orchard asks once for your password to
  update the rule, and `orchard doctor` then no longer flags a running
  ModemManager.

### Command line

- `orchard install` builds more camera and audio firmware from Apple's own
  images: the iPhone 6s cameras' tuning files (set-files) from iOS's shared
  library cache (jeroentrappers), the iPhone 5 cameras' firmware and
  set-files from iOS 8.4.1 (brkosebay), and the SmartIO firmware the iPad
  Pro (1st generation) needs for audio (danlovaj). Orchard's device
  recipes use them as they land.

- On Linux, an A12 device entered by a usbliter8 board starts by the ibss
  route: the boot request can end in a USB protocol error while the iBSS
  takes over, and the run no longer stops there (17xande).

- On Linux, the iPhone 5s and other A7 devices start by the ibss route:
  the boot ROM's new DFU session after gaster can show as a USB protocol
  error instead of a disconnect, and the start no longer stops there
  (ashtonamory).

- The A13 iPhones (iPhone 11, 11 Pro, 11 Pro Max, SE 2nd generation) get
  their boot firmware built as the A12's: their patched iBSS takes the same
  borrowed manifest, so no manifest of your own is needed.

- `orchard build` makes RAM payloads for every 32-bit board, such as the
  iPad 4: the kernel goes behind m1n1's 32-bit build, as `orchard run`
  starts them. The loader follows the board's boot route, so the iPad 3rd
  generation gets m1n1 too; a platform's `loader` line is no longer read.

- A 32-bit board whose firmware is not encrypted, such as the iPad 4 on
  iOS 10.3.4, boots past its iBSS after a Pico's checkm8: Orchard sends
  the plain iBEC there instead of stopping for an encrypted one.

- `orchard resize --amethyst` makes room on iOS 12.2 to 13.7 without DFU
  mode and from any computer, Linux included: Resize APFS comes inside the
  Amethyst app, signed with your Apple ID. The iPhone 5s, iPad Air and iPad
  mini 2 and 3 can now make room without a Mac.

- Touch firmware builds for the iPad Pro 9.7-inch Cellular (J128), whose
  touch settings leave out the "Power Off On Reset" flag. Firmware for
  devices whose settings carry the flag is unchanged.

- On Linux, `orchard doctor` says when fwupd or ModemManager is running,
  with the command that stops it: either can take the device as it comes
  back on USB during a start (fwupd its USB interface, ModemManager its
  serial console). usbmuxd is still needed and not flagged (li0nic).

## [0.3.16] - 2026-12-03

### Installer and launcher

- The erase confirmation accepts yes reliably again: an Esc or arrow key
  pressed before it no longer turns "yes" into a refusal. Typing the next
  password or PIN right after Enter no longer loses its first keys.

## [0.3.15] - 2026-12-03


### Installer and launcher

- The terminal installer shows 'Reconnect the cable' while you type your
  password, instead of waiting silently.

- On Linux, a start through palera1n or checkra1n begins only once the
  computer has given your account access to the device, so the tool is no
  longer refused it in its first moment. When a tool is refused the device
  anyway, as it comes back on USB during the exploit, the start ends with
  "USB permission: … was refused the device" and how to fix it (Orchard's
  USB rule, or starting orchard with sudo), instead of "Pongo did not
  appear on USB" or a timeout. The iOS 12 to 14 start with checkra1n
  reports checkra1n's own failure about a minute after it gives up, instead
  of "usbmuxd is not running" seven minutes later.

- Choosing Dopamine in the Options after a start with palera1n didn't work
  now switches to Dopamine: the installer finds the device again as it is,
  and Continue installs the helper app. Before, it kept sending the device
  back into DFU mode for palera1n.

- Installing the helper app with an Apple ID (xtool, on Linux and on a Mac
  without Xcode) shows what xtool says, line by line, in the installer's
  Details and the run log, like palera1n's output, and gets through
  xtool's questions without a terminal: when a free Apple ID already has
  its maximum of development certificates, the old one is replaced (this
  failed with "Cancelled." before), and an Apple ID in several teams
  signs in with the first. It no longer waits forever: xtool is stopped
  after 10 minutes, and a question it has never been seen to ask ends the
  step at once, with that question as the error. The Apple ID, password and two-factor code
  never appear in Details or the run log. Xcode's install on a Mac shows
  its lines the same way, and checkra1n's output, a failed USB permission
  setup on Linux and failed usbipd steps on Windows now reach the run log.

- The nightly carries the graphical installer and the launcher too, and a
  release is that nightly promoted: the same files, with only the version
  written in, published minutes after the version change instead of being
  built again. What was tried as the nightly is what ships. One command
  installs the nightly command line and graphical installer with Omarchy A
  (docs/install.md, "A preview of the next release").
- The installer's last screen says in one plain sentence how to get back to
  the system later, with the new Orchard app, instead of an extra line saying
  where Orchard is.
- The installer shows the device's own short name to sign in with
  (`ssh ipad`), and on a Mac a yellow hint to allow the accessory, now also
  on the end screen, where the started system asks for it again.
- When checkra1n's start fails on Linux for an A7 device, the installer and
  `orchard resize --checkra1n` say under the error that checkra1n's Linux
  build doesn't support A7 devices officially and that this step can be run
  from a Mac while the rest of the install works from Linux.

### Command line

- After a first install, new terminals find `orchard`. Where `~/.local/bin`
  wasn't on PATH yet (Linux Mint and other distributions add it only if it
  existed at login), install.sh adds it once to the shell's startup file
  (bash, zsh or fish, in the home directory) and prints the one command that
  makes `orchard` work in the current terminal too. Before, every new
  terminal said "orchard: command not found" until the next login.

- A device stuck in recovery mode starts iOS again with one command:
  `orchard recovery auto-boot on` switches auto-boot on, saves it and
  restarts the device (`--no-reboot` leaves it in recovery mode;
  `orchard recovery auto-boot off` switches it off). Where iBoot refuses to
  save settings, as on iOS 18, it says the setting holds until the next
  restart only and restarts the device anyway. The installer's guided run
  into DFU mode no longer stops on that refusal either ("the device
  rejected the request").

- Boot and firmware data can take an archive member from another pinned
  restore image, as the A12's GPU firmware from iOS 17.1.1 for an iBoot from
  18.7.10 needs.

- On Windows (WSL), orchard hands the device to WSL by itself in each of
  its modes: the first time a command, the installer or the launcher looks
  for a device, it shares every USB identity of the device with WSL through
  usbipd-win after one Windows administrator prompt, and keeps it attached
  while it restarts into recovery, DFU, Pongo, m1n1 and Linux. Before, a
  flow waited forever as soon as the device changed modes. Without
  usbipd-win orchard offers to install it; `orchard setup usbipd` does it
  all explicitly and `orchard doctor` reports it.

- `orchard update` says which release it installed and which it replaced
  ("orchard 0.3.14 is installed (was 0.3.11)") instead of a build's commit,
  and gets past a moment's server error from GitHub, which stopped it with
  "http status: 500". `--nightly` still names the build.
- Firmware recipes can inflate a gzip file (`gunzip@1`), for the iPhone
  7's camera firmware, which iOS keeps gzipped in the system volume
  (`adc-hephaestus.bin.gz`).
- Firmware recipes can take the speaker protection firmware of the iPhone
  XR's audio codec from the IPSW (`cs42l75-clp@1`, from
  `Firmware/N841_CallanFirmware.im4p`): without it the XR's speakers stay
  silent under Linux.
- The 32-bit boards (iPad 2, iPad mini, iPad 3, iPad 4, iPhone 5) start
  from kDFU, which their jailbroken iOS enters with kloader: `run`,
  `install` and `launch` take a board the data lists with the `kdfu` entry
  in DFU mode without a mark as ready, as they take a Pico's checkm8, and
  then start it by the same `ibss` route as every other board (patched iBSS
  and iBEC, Apple's device tree, m1n1's 32-bit build, `bootx`). The device
  tree now goes decrypted where its key is known, which an iBEC started from
  kDFU needs; a DFU mode that turns out to be the untouched boot ROM is said
  so instead of a timeout.
- Firmware recipes can take the iPhone 8, 8 Plus and X's SmartIO firmware
  (`smartio-from-kernelcache@2` with `com.apple.driver.AppleT8015SmartIO`)
  and their GPU firmware (`agx-g10p-firmware-from-kernelcache@1`) from the
  kernelcache.
- Firmware recipes can take the A10 video encoder's firmware from the
  AppleAVE2 kext in a kernelcache (`ave2-firmware-from-kernelcache@1`),
  for hardware H.264 and HEVC encoding on the iPhone 7 and 7 Plus and the
  iPads 6 and 7.

## [0.3.14] - 2026-12-02

### Installer and launcher

- On iOS 12 to 14 (A7 to A11) the storage split no longer waits forever at
  "Starting your iPad": checkra1n's start now brings its loader and SSH
  server into iOS, which the split goes through. It runs checkra1n 0.12.4
  for this, as `orchard resize --checkra1n` does too; the 0.1337.3 used so
  far booted iOS without them. On an Apple silicon Mac this checkra1n needs
  Rosetta, and the run says so when it is missing.
- The start of a device in m1n1 mode no longer fails with "no serial port
  for the device" on macOS when the host has not published the port yet
  (seen as `ChainFailed("opening the m1n1 proxy: …")` a fraction of a
  second after the device re-enumerates): the port is looked for again
  for a few seconds before the run gives up.

## [0.3.13] - 2026-12-02

### Command line

- A RAM payload's `orchard.toml` can name the static tools it carries
  (`tools = ["dropbear", "dropbearkey", "iw"]` under `[payload]`), from
  orchard's RAM tools list; a name the list lacks is refused with what it
  has. Without the setting a payload carries every tool, as before.
- The iPad 8's touch firmware can be made: firmware recipes can send a
  touch image in the small pieces the iPad 8's touch controller takes
  (`z2fw-from-mtfw@2`), and two more of its calibrations reach the
  controller.

### Installer and launcher

- On Linux, allowing USB access no longer fails when the desktop's password
  dialog can't authorise (WSL, sessions without a polkit agent): the terminal's
  sudo asks instead. On WSL it asks there right away.
- Installing a system (`orchard install` and the installer app) uses the
  device data, boot routes and firmware recipes of the orchard release the
  system was built on, so they match the kernel and boot files it installs.
  A release that doesn't name one, and the launcher, use orchard's newest
  release as before; `--data` and `ORCHARD_DATA` still come first.

## [0.3.12] - 2026-12-01

### Command line

- Booting Linux on the iPhone XR now starts its SmartIO coprocessor. The
  patched iBoot is given SmartIO's firmware from the phone's IPSW before
  m1n1, as iBoot loads it on iOS. Any board whose data lists firmware for
  iBoot to load gets the same; the boot log shows a line for each one
  sent.

### Installer and launcher

- The launcher's iPhone XR boot starts the SmartIO coprocessor as well,
  as the command line's does.

## [0.3.11] - 2026-12-01

### Command line

- `orchard dfu enter` brings the connected iPad or iPhone into DFU mode, as
  `palera1n -D`: from iOS through recovery mode by itself, then the button
  steps for the model, and nothing started there. `orchard run` guides the
  same way when the device isn't in DFU mode yet.

## [0.3.10] - 2026-12-01

### Installer and launcher

- On Linux, starting or installing no longer fails with "permission denied"
  when the device moves to its next stage (DFU, Pongo, m1n1, the install
  system, its serial console): Orchard waits the moment until the computer
  gives access, instead of failing the whole attempt.

## [0.3.9] - 2026-12-01

### Installer and launcher

- In the command-line installer, arrow, Delete and Home keys in the password
  fields no longer end up in the password: the device's password is the one
  that was typed.
- One install script per distribution, with the terminal installer as an
  option (`curl … | sh -s -- --cli`) instead of a second script; both modes
  first install `orchard` with its own install script.
- What installing needs from the computer (usbmuxd, and the libraries for
  the installer's window) is offered once, by `orchard setup --ask`, with
  apt, dnf, pacman, zypper, apk or xbps, and only installed after you say
  yes.
- The installer's install command also installs `orchard`, the command line,
  in ~/.local/bin, for `orchard ssh-access` and `orchard shell`.
- Plain `ssh` works for every device, with no SSH key of your own and after
  any number of reinstalls: an install with SSH (and `orchard ssh-access`)
  gives the device a short name, `ssh tablet@ipad`, then `ipad-2`,
  `iphone`, kept for that device through reinstalls, in
  `~/.ssh/orchard.conf`. `ssh tablet@172.16.42.1` reaches the one device
  that is connected.
- On Linux the installer no longer fails with "permission denied" when it
  first reaches the device's install system; it waits the moment until the
  computer gives access.
- On Linux without usbmuxd, the graphical installer's connect screen says to
  install it too.

### Command line

- `orchard` installs and updates to the latest release instead of the
  newest build of main (`--nightly` for that); its install script is
  `https://github.com/OrchardLinux/tools/releases/latest/download/install.sh`.
  An installed `orchard` that is as new or newer (a nightly) is kept, by the
  script and by `orchard update`.

## [0.3.8] - 2026-12-01

### Installer and launcher

- The iPhone 6s and 6s Plus, the iPhone SE and the other models Apple built
  in two versions install: once DFU mode told which version it is, the
  install stopped with "the kernel package is not resolved yet". The
  installer now fetches that version's kernel and firmware.
- On Linux without usbmuxd, the command-line installer says to install it
  instead of asking for a replug: without it, no device running iOS answers
  or shows "Trust This Computer".

### Command line

- `orchard run hardware-check` builds and boots one of orchard's examples by
  name, without cloning orchard; `orchard build NAME` builds it. A directory
  of that name in the current folder still wins (`./NAME` always means it),
  and an unknown name lists the examples.

## [0.3.7] - 2026-12-01

### Installer and launcher

- The iPad Pros from 2018 on, and the iPad Air 4, iPad mini 6, iPad 10 and
  later, are drawn without a Home button and shown the volume-button
  sequence for DFU mode, as they have no Home button.

## [0.3.6] - 2026-12-01

### Installer and launcher

- The installer's tips say plainly that Apple's USB-C to Lightning cable isn't
  supported: starting the device fails with it. Any other USB-C to Lightning
  cable works, and so does a USB-A to Lightning cable.
- Every device Orchard builds for shows as supported; the amber
  "experimental" badge is gone.

## [0.3.5] - 2026-12-01

### Installer and launcher

- A restart now clears a storage split whose outcome stayed unknown, so a
  new split can start; before, the iPad refused every split, restarts
  included (Resize APFS 0.4.8 in the installer's iPad helper).

## [0.3.4] - 2026-12-01

### Command line

- Several devices can run Linux on the same computer at once, each worked
  on by its own agent or script. `shell`, `exec`, `push`, `pull`,
  `ssh-access` and `capture-adt` take `--location` and `--ecid`, and inside
  `orchard session` they work on the session's device. SSH reaches each
  device through its own USB network interface, although every device has
  the same address. With two running systems and no device named, they
  ask which one, instead of picking the RAM payload.

### Installer and launcher

- A split that shrank iPadOS but stopped before its partition was shrunk
  is finished when the same size is chosen again. The installer took it as
  done and started the install, which then found no room.

## [0.3.3] - 2026-11-30

### Installer and launcher

- When a storage split ends without the iPad being sure of the result, the
  installer (on the Mac and in the app on the device) keeps showing why it
  stopped and says to restart the device before trying again, instead of a
  generic refusal on every retry.
- On Linux, the automatic USB port reset after checkm8 runs again. It never
  found the port before, so a device that didn't come back by itself needed
  a replug.

## [0.3.2] - 2026-11-30

### Command line

- The ibss route builds its patched iBSS for the A12 iPads (iPad 8, iPad
  mini 5, iPad Air 3), where it failed before, and for the A12X and A12Z
  iPad Pros (2018 and 2020). These iPads' last iOS 18 is 18.6.2, and the
  A12 patcher used to need 18.7.10.

- `orchard run --pongo FILE` starts the device through that Pongo; before, it
  was used for the build only, and the start went through the released one.
- `orchard resize --checkra1n` no longer stops with "usbmuxd is not running"
  on Linux systems that stop usbmuxd while no device runs iOS (Fedora does):
  the wait for iOS goes on until usbmuxd is back.
- `orchard install --disk [FILE]` installs into a disk file on this computer
  instead of the device's storage, which stays as it is: by default
  `<distribution>-<board>.img` in Orchard's disks folder. A file of that name
  already there is never overwritten without asking (another one beside it,
  or replace it); `--another` and `--replace` answer without a terminal.
- `orchard launch --disk [FILE]` starts a system installed into a disk file,
  with the device in DFU mode, and serves the file until the system shuts
  down. Without `FILE` it takes the disk file made with this device. A
  dropped or replugged cable only pauses the system, and the computer stays
  awake while it serves. `--disk FILE --list` lists the file's systems.
- `orchard launch` and `orchard run` wait for a device whose boot ROM a board
  enters (usbliter8, such as the iPhone XR) to come in pwned DFU mode, as
  `orchard install` does, instead of stopping at once: up to 10 minutes
  (`ORCHARD_PWNED_DFU_SECONDS`), announced with `--json` as the `needs`
  event `pwned-dfu`. If it doesn't come, or with `--no-wait` at once, they end
  with status 5.
- Orchard's cache, with its downloads, builds and run logs, is now in
  `~/Library/Caches/orchard` (macOS) or `~/.cache/orchard` (Linux), matching
  the command's name. The first run moves an existing `orchard2` cache there,
  so nothing is downloaded or built again.
- A file that is not what it should be (error code `format`) now ends
  `orchard run` and the other commands with exit status 16 instead of 5.
  Status 5 means the same everywhere: something is needed from you first.

### Installer and launcher

- The installer's last screen says "Omarchy A is ready" once the started
  system says so (its PIN screen is on), instead of only "is starting";
  `orchard install` ends with the same line. Releases that name a ready file
  get it; it needs orchard's install step from the same release. It listens
  for 3 minutes (`ORCHARD_READY_SECONDS`; 0 doesn't wait).
- The run log's first line names the commit the app was built from and the
  computer (for example `orchard 0.3.2 (4f9a35f2c838), linux x86_64`), as
  the command line's does, and the log says which palera1n release each
  fetch brings.

## [0.3.1] - 2026-11-30

### Command line

- `orchard build` in a distribution gets the orchard parts the release
  declares (`inputs` under `[release]` in its `orchard.toml`) before it runs
  the build script, and hands them over as `--inputs FILE`. Build scripts
  no longer call `orchard` back: `ORCHARD_TOOL`, `ORCHARD_CACHE` and
  `ORCHARD_KERNEL_TREE` are gone. A distribution without `inputs` is
  refused with what to add.

- On Linux, the ibss route gets past gaster: the device no longer connects
  and disconnects over and over after "Now you can boot untrusted images",
  and the iBSS goes out. The route waits up to 30 seconds for the device to
  connect again after gaster, says so once and again when it is back;
  `ORCHARD_GASTER_RECONNECT_SECONDS` sets the wait.
- `orchard install` asks for a lock screen PIN only when the system being
  installed uses one (full Omarchy doesn't); the account is done with the
  password alone, and `--pin-file` is not needed.

### Installer and launcher

- A distribution's `install.sh` now also puts Orchard, the launcher, on the
  computer, next to the installer, so it is there before any install (and
  for systems installed with the command line). A launcher already there
  that is as new or newer stays.
- A device just plugged in no longer shows "connected but isn't responding"
  while it is still getting ready: the warning waits until it has gone
  unanswered for 10 seconds (`ORCHARD_UNRESPONSIVE_SECONDS` changes it). The
  command line's `orchard install` waits the same.
- The installer's account screen shows the lock screen PIN fields only when
  the system being installed uses a PIN. Without one, the password alone
  finishes the screen.

## [0.3.0] - 2026-11-29

### Command line

- `orchard install` follows the installer's new flow on the terminal. It
  starts from the device running iPadOS or iOS and says what to do in every
  other mode: nothing connected, recovery, DFU, pwned DFU, Linux running.
  With the Dopamine helper it asks for the Apple ID, its password and
  Apple's code, lists the steps on the device, and `r` installs the helper
  app again.
- Without `--split` or the new `--no-split`, `install` offers both in the
  terminal, to choose with the arrow keys, in place of a yes/no question.
- `install --access palera1n|checkra1n|dopamine` names the helper that
  resizes; `--ios VERSION` answers which iPadOS a device in DFU or recovery
  mode has; `--apple-id` and `--apple-password-file` answer the sign-in.
- `install` and `launch` take `--palera1n-version 3|2.4` and
  `--port-reset SECONDS` (Linux; 0 turns the USB port reset off).
- `install --split` on a device in pwned DFU mode asks for a normal restart
  first; before, it went straight to the install.
- A RAM payload carries `sfdisk` at `/usr/sbin/sfdisk` where orchard's tools
  have it: BusyBox's `fdisk` writes no GPT.
- The USB port reset on Linux also follows checkra1n and gaster (the iBSS
  route): where the device drops off USB after the exploit and stays away,
  its port is switched off and on again, as with palera1n. checkra1n's start
  for `resize --checkra1n` keeps the other CPU cores busy with `--busy-cpu`.
- `resize --checkra1n` follows a restart: when Resize APFS renames iOS's update
  snapshot and restarts the device, the command asks for DFU mode, starts it with
  checkra1n again and puts the app back, instead of waiting for an answer that
  cannot come.

### Installer and launcher

- The tools a device is started with are fetched once the device is found:
  those of the helper and the way of starting in effect for it, and those
  chosen in the Options when the dialog is closed with Done. Before, only
  palera1n came ahead, for every device, and the rest at its step.
- On a Mac, the DFU steps say that the Finder may ask to update or restore
  the device, and to click Cancel there.
- A device that needs a board for pwned DFU mode is left running iOS when
  the split is skipped, and restarted normally after the split: the board
  takes it from a normal iOS.
- Installing the helper app shows Details with each step. A locked device
  is said in plain words instead of Xcode's output. The signing profile of
  an earlier run is used again while it lasts, so a second try starts at
  once. An iPhone XR and later running iOS is found, drawn without a Home
  button, and takes the helper app (its identifier in the form Xcode asks
  for).
- The helper app on the device: its Storage access page is as designed
  (icons, the steps in one line with their arrows, the amber note about
  reopening the app). With Resize APFS on the same device, a screen restart
  one app asked for no longer opens the other.
- A download that was cut off goes on where it was when the installer or
  `orchard install` is started again, in place of starting over. While the
  install waits for the system image, it says how far the download is.
- The installer, the launcher and `orchard install` read which helpers and
  ways of starting a device has from the release's board data; they dropped
  that file when unpacking it, and so offered palera1n alone.
- The installer and the launcher start from a device that runs iOS or iPadOS:
  plug it in, unlock it, tap Trust. They restart it into recovery mode
  themselves and guide the few seconds of buttons from there; the same
  before the install. A device already in DFU, pwned DFU or recovery mode is
  taken as it is.
- "Found your iPad" names the model, the iOS or iPadOS version and the mode,
  and says what comes next. Where the version can't be read (DFU and
  recovery mode) it asks whether it is 15 or later.
- Options, beside Continue: what starts the resize helper (palera1n,
  checkra1n or Dopamine) and what starts the system (palera1n, checkra1n or
  iBSS), the palera1n version, and on Linux the wait before the USB port
  reset and keeping the CPU cores busy.
- Dopamine as the resize helper, the only one on A12 chips: the window signs
  the helper app with your Apple ID (it asks for it where Xcode has none),
  installs it and waits while you turn on Developer Mode and open it.
- A12 devices: the install and the launcher wait for the device in pwned DFU
  mode, which a usbliter8 board brings it into.
- Starting your iPad is one screen; "Reconnect the cable" appears only after
  the start has stalled for 30 seconds.
- `orchard install --json` and `orchard launch --json`: the state before a
  device is connected is `connect` (it was `waiting-for-dfu`), and several
  devices are `several`.


## [0.2.1] - 2026-11-29

### Command line

- `resize --checkra1n` follows a restart: when Resize APFS renames iOS's update
  snapshot and restarts the device, the command asks for DFU mode, starts it with
  checkra1n again and puts the app back, instead of waiting for an answer that
  cannot come.
- The ibss route gets into the boot ROM on Linux computers where gaster lost
  the device within seconds: gaster aborts each setup transfer at once there
  (`ORCHARD_GASTER_ABORT_MAX` still sets it), and after gaster the route waits
  for the device to connect again instead of failing with "DFU clear status:
  the device disconnected".

## [0.2.0] - 2026-11-29

### Command line

- Firmware recipes can extract the A7's GPU firmware: step
  `agx-g3-ldr-from-kernelcache@1` takes AGXFirmwareKextG3's META LDR from an
  iOS 12 kernelcache, found as the A8's is (the A7 boards' recipes in orchard
  pin it as `apple/gfx-s5l8960x.bin`).
- The command line is called `orchard` now (it was `orchard2`) and replaces
  orchard's Python tool. Each release carries it for macOS and Linux. Install it with
  `curl -fsSL https://raw.githubusercontent.com/OrchardLinux/tools/main/install.sh | sh`;
  `orchard update` fetches a newer one.
- `install` and `launch` take `--boot ROUTE` to choose how the device starts
  (palera1n, checkra1n, or the ibss route through gaster), from the boards'
  `routes.toml`. The ibss route also runs on the 32-bit boards and, from a
  boot ROM that usbliter8 entered, on the A12.
- `install` and `launch` take `--m1n1 FILE`, a local m1n1 instead of the
  published one, for boards whose m1n1 support is not published yet. A file
  of the wrong kind for the route is refused before anything is sent.
- `install NAME --kernel DIR` installs a release with a kernel built from
  your own tree; with `--data` and `--m1n1` that also covers a board no
  release lists yet. The kernel tree option is `--kernel` everywhere now
  (`--kernel-tree` still works), and `run --kernel` takes a tree or a
  finished image.
- On the A12 boards Apple's boot loader is no longer asked for a verbose
  start, as on every other chip.
- `run` in a directory with nothing to run says so and names what works
  from anywhere.
- `install`, `launch` and `run` take `--busy-cpu` (Linux, off by default):
  for computers where checkm8 only gets in under load, the exploit runs on
  one core while the others are kept busy, until PongoOS is up or, by the
  ibss route, gaster is in the boot ROM.
- On Linux the USB port reset after checkm8 waits 10 s instead of 2.5 s, so
  it no longer comes while the device is returning by itself.
- `install` works on the 32-bit boards: it reads their LwVM disk, offers the
  free space, and adds a boot partition and a root.
- With the device in recovery mode, `install` and `launch` guide it into
  DFU mode step by step.
- `install` says "Still downloading NAME" while the device is ready and
  the system is not there yet, and starts the install when it is, instead
  of standing at "Writing the system 0%".
- `run` starts a RAM boot on every board by its route; `run SOURCE` takes
  the options `build` wrote; `--no-wait` ends once the start has gone out;
  in a distribution checkout it starts that distribution's installer system.
  A first payload takes the nightly's kernel instead of compiling one.
- `resize` puts Resize APFS on the device and starts it, through palera1n,
  checkra1n or, on a Mac, Dopamine (signed with Xcode or xtool).
- `ssh-access` sets up SSH for a system that was installed without it.
- `capture-adt` reads Apple's device tree from a device a RAM payload runs
  on, for bringing up a board.
- On Linux without USB devices, `orchard` says why; in WSL, how Windows
  hands the device over.
- A failed download or unusable file is reported in the same words as the
  installer window.
- `launch` says when a device has nothing installed.
- Firmware recipes can take a kext's firmware from an iOS 16 or later
  kernelcache too, and the new step `section-from-kernelcache@1` takes any
  one section of a kext whole (`bundle`, `segment`, `section`): the
  iPhone XR's PMP firmware comes this way.

- `install`, `launch` and `run` keep one run log, named by when the run
  started (`logs/2026-11-28-114812-run.log` in the cache): orchard's own steps and
  the output of palera1n, checkra1n and gaster in one file, in order, each
  line with the seconds since the start and who said it. It shows every
  step of the USB port reset, the busy cores, what USB showed and why a tool
  was ended. A cancelled run keeps its log up to there, the ECID is left
  out, a failed `run` ends with the log's path, and a run that worked
  has its result as the log's last line.
- By the ibss route the run log shows each stage gaster tries and whether
  it worked; until now gaster said nothing while it entered the boot ROM.
  A device that leaves DFU mode while gaster enters the boot ROM ends the
  run at once and says so, instead of after two minutes, and the log shows
  how gaster's attempts went. `ORCHARD_GASTER_USB_TIMEOUT`,
  `ORCHARD_GASTER_ABORT_MIN` and `ORCHARD_GASTER_ABORT_MAX` set gaster's
  timing for a computer where it does not get in.

### Installer and launcher

- With the device in recovery mode, the window guides it into DFU mode in
  five steps, with a countdown on the step that is running.
- Create your account says "Still downloading NAME." and keeps Install off
  while the device is ready and the system is not there yet, instead of
  going on to "Writing the system" at 0%.
- `ORCHARD_BUSY_CPU=1` turns on `--busy-cpu` for the windows; the longer USB
  port reset on Linux applies to them too.
- The launcher's program file is `orchard-launcher`, so it no longer has the
  command line's name.
- Bundle identifiers are under `org.orchardlinux`.
- The window's log is the same run log as the command line's, with the
  tools' output in it.
## [0.1.5] - 2026-11-25

Releases up to 0.1.5 have no changelog entries; their notes are on the
[releases page](https://github.com/OrchardLinux/tools/releases).
