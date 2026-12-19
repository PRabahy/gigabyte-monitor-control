# PawnIO module

`AMDFamily17.bin` is the official, signed **AMDFamily17** module from
[PawnIO.Modules](https://github.com/namazso/PawnIO.Modules), release
[0.2.12](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.12) (`release_0_2_12.zip`),
unmodified. SHA-256: `dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91`.

- License: LGPL-2.1 (see `COPYING.LGPL-2.1`). Copyright (C) 2025 namazso.
- Source: [AMDFamily17.p](https://github.com/namazso/PawnIO.Modules/blob/main/AMDFamily17.p).

The tray app loads it into the [PawnIO](https://github.com/namazso/PawnIO) driver (installed
separately, from [PawnIO.Setup](https://github.com/namazso/PawnIO.Setup/releases)) and calls its
`ioctl_read_smn` function to read the CPU temperature register. The PawnIO driver only accepts
modules signed by its author, so this file can't be rebuilt from source here; to update it, take
the module from a newer PawnIO.Modules release.
