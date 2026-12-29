// The entries of `by_hash::OWN_PART_LDS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // The local exposure grid: a group of 8 x 8 threads, one console wave64, each with 32 dwords
    // of LDS (64 x 128 = 8192 bytes, all the program has) to sort a tile's brightness into 32
    // steps. Every write goes through one address, v4 = (v1 + 8 * v0) * 128 at 0x0054-0x0068,
    // v0 and v1 the thread's x and y, 0..7: 8x + y is each of 0..63 for one thread, so v4 starts
    // a part of 128 bytes no other thread has. The writes:
    // - 16 `ds_write2_b32` of zero at 0x0070-0x0140, dwords 0..31 of v4;
    // - in the loop over 8 x 8 texels (s99, s104: 0, 8, .. 56, the wave's own counters), for the
    //   lanes `s_and_saveexec_b64` 0x01bc leaves, `ds_add_u32` at 0x060c and 0x0614 to
    //   v4 + 4 * step. The steps are `v_min_u32 31` at 0x05b0 and 0x05f0, so 0..31 whatever the
    //   texel holds (a NaN too): at most v4 + 124.
    // Neither returns a value, and the loop reads no LDS and holds no lane read or lane count.
    // Other threads' parts are read only behind the loop (`ds_read2st64_b32` 0x068c-0x092c, by the
    // threads below 32: one step of all 64 parts); the meeting before that region stays. The one
    // unordered-access write is behind those reads.
    0xfd46_5200_3220_8bed,
    // (The two below are read from the translation's listing, not from the console code: the
    // places are the translated program's own values.)
    // A filter over a cache of half-float pairs: a group of 8 x 8 threads, one console
    // wave64, thread number t = 8y + x from the thread's x and y (0..7), each of 0..63 for one
    // thread. Six LDS writes, all plain stores, none read back before the last of them:
    // - two at bytes 8t and 8t + 4, two at 8t + 512 and 8t + 516 (every thread);
    // - two at 8 (64 + t) + 512 and + 516, by the threads of rows 0..3 alone (t below 32).
    // 8t spans 0..504, 8t + 512 spans 512..1016 and 8t + 1024 spans 1024..1272 for t below 32:
    // three ranges that do not meet, and within each a thread's 8 bytes are its own.
    // Every read (two dwords at 8 times a cache place, of any thread's part) lies behind the
    // last write; the meeting before the reads stays.
    0xf753_697c_1c03_772b,
    // Its twin with the thread number t = 8x + y: the same six stores, at 8t and 8t + 4, at
    // 8t + 512 and 8t + 516, and (half of the threads) at 8t + 1024 and 8t + 1028: 0..511,
    // 512..1023 and 1024..1535, of the 1540 bytes it has. Every read lies behind the last write.
    0x3d00_2bca_5106_9e01,
    // A volume's cells lit from 24 neighbours: a group of 4 x 4 x 4 threads, one console wave64,
    // thread number k = 16x + 4y + z from the thread's x, y and z (0..3), each of 0..63 for one
    // thread. Three LDS writes, all plain stores, at bytes 12k + 8, 12k and 12k + 4: the 12
    // bytes at 12k are the thread's own (12k spans 0..756, a part every 12 bytes). The 24
    // reads of other threads' parts follow the writes; the meeting before them stays.
    0xa64f_464c_720e_baed,
]
