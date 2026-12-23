# PawnIO modules

Official, signed modules from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules), release
[0.2.12](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.12) (`release_0_2_12.zip`),
unmodified.

| File | Used for | Source | SHA-256 |
|---|---|---|---|
| `AMDFamily17.bin` | CPU temperature (`ioctl_read_smn`) | [AMDFamily17.p](https://github.com/namazso/PawnIO.Modules/blob/main/AMDFamily17.p) | `dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91` |
| `LpcIO.bin` | CPU fan speed | [LpcIO.p](https://github.com/namazso/PawnIO.Modules/blob/main/LpcIO.p) | `b3896a1cab0d808fca31fe2ebcae045d59dac690da87b17c858bb8da357eb45e` |

License: LGPL-2.1 (see `COPYING.LGPL-2.1`). Copyright (C) 2023-2025 namazso.

The tray app loads them into the [PawnIO](https://github.com/namazso/PawnIO) driver (installed
separately, from [PawnIO.Setup](https://github.com/namazso/PawnIO.Setup/releases)). The driver only
accepts modules signed by its author, so these files can't be rebuilt from source here; to update
them, take the modules from a newer PawnIO.Modules release.
