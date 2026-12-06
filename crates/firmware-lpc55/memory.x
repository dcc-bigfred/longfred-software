/* LongFred v1b — LPC55S69 core 0 (plan v1b §5.3, §10.2).
 *
 * The application is the embassy-boot ACTIVE partition: 0x4000..0x9D000
 * (612 KiB) after the bootloader (crates/bootloader-lpc55, 0x0..0x4000);
 * flash ends below the protected flash region (PFR). ISP / SWD write the
 * merged image (`make dist-v1b`) or the bootloader once and then this.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00004000, LENGTH = 0x99000
  /* SRAM0..3 (4 x 64 KiB, contiguous). USB RAM (16 KiB) holds the USB1
   * host buffers (W1). */
  RAM   : ORIGIN = 0x20000000, LENGTH = 256K
  /* Driver overlay (plan v1b §5.3, D36, D37): code that runs from RAM and
   * is stored in U2, not in the internal flash. SRAMX is on the code bus;
   * SRAM4 follows SRAM3. Both are used by nothing else. Two phases share
   * them, one loaded at a time: "run" at the usual addresses, "start" at
   * the secure aliases of the same RAM (address bit 28; the core runs
   * secure, SAU off, like the ROM API at 0x1300_0000). Distinct addresses
   * keep each phase's lld thunks out of the other's branch range (±16 MiB)
   * and every address of the image unambiguous for the tools. */
  SRAMX   : ORIGIN = 0x04000000, LENGTH = 32K
  SRAM4   : ORIGIN = 0x20040000, LENGTH = 16K
  SRAMX_S : ORIGIN = 0x14000000, LENGTH = 32K
  SRAM4_S : ORIGIN = 0x30040000, LENGTH = 16K
  /* Not on the chip: load address of the overlay sections, so that no flash
   * image or probe contains them. `longfred-image-tool overlay` makes the
   * overlay file from them. */
  OVLSTORE : ORIGIN = 0x70000000, LENGTH = 1M
}

/* Overlay of the RTL8852BU driver (image longfred-v1b-ax), by module /
 * function of `longfred_rtl8852b`, matched by the v0 mangled names of the
 * function sections (`*17longfred_rtl8852b<len><module>*`). An input
 * section goes to the first output section that matches it, so the order
 * below is the priority:
 *
 * 1. `.text_keep` (flash): what the patterns of 2. / 3. would catch but
 *    must stay resident — `Debug` of driver types (errors are formatted
 *    after the phase that made them may be gone) and functions shared by
 *    both phases;
 * 2. phase "start" (`.ovl_start_*`): `probe::probe` (polled through
 *    `outlined`, so a function of its own), `chip::start` and the modules
 *    only they use;
 * 3. phase "run" (`.ovl_run_*`): channel, calibrations, TSSI, role.
 *
 * `board::overlay::ensure_phase` loads one phase from U2 at a time: "start"
 * at each dongle bring-up, "run" after `chip::start` returned. In the
 * other images nothing matches and all sections are empty. Calls between
 * RAM and flash go through linker thunks (beyond the ±16 MiB of BL).
 * `longfred-image-tool overlay-refs` checks that no phase refers to the
 * other one (also through resident code), and that only the dongle session
 * calls into them; when it reports a function shared by both phases, add
 * it to `.text_keep`. */
SECTIONS
{
  .text_keep : ALIGN(4)
  {
    __stext_keep = .;
    *(.text.*17longfred_rtl8852b*5Debug3fmt*)
    *(.text.*17longfred_rtl8852b*7Display3fmt*)
    *(.text.*17longfred_rtl8852b4fwdl12fwcmd_header*)
    *(.text.*17longfred_rtl8852b4fwdl8h2c_desc*)
    *(.text.*17longfred_rtl8852b4fwdl6H2cOut4send*)
    *(.text.*17longfred_rtl8852b5power12read_xtal_si*)
    *(.text.*17longfred_rtl8852b5power13write_xtal_si*)
    *(.text.*17longfred_rtl8852b3rfk5apply*)
    *(.text.*17longfred_rtl8852b3rfk6rx_dck*)
    *(.text.*17longfred_rtl8852b3rfk12wait_rx_mode*)
    *(.text.*17longfred_rtl8852b3rfk3run*)
    *(.text.*17longfred_rtl8852b3dpk4rf_r*)
    *(.text.*17longfred_rtl8852b3dpk4bb_r*)
    *(.text.*17longfred_rtl8852b3dpk4bb_w*)
    *(.text.*17longfred_rtl8852b7channel11ppdu_status*)
    . = ALIGN(4);
    __etext_keep = .;
  } > FLASH

  /* `.text` follows `.text_keep` (cortex-m-rt only PROVIDEs `_stext`). */
  _stext = ALIGN(__etext_keep, ALIGNOF(.text));

  .ovl_start_x : ALIGN(4)
  {
    __sovl_start_x = .;
    *(.text.*17longfred_rtl8852b5probe*)
    *(.text.*17longfred_rtl8852b4chip5start*)
    *(.text.*17longfred_rtl8852b3mfw*)
    *(.text.*17longfred_rtl8852b5fwhdr*)
    *(.text.*17longfred_rtl8852b8mac_init*)
    . = ALIGN(4);
    __eovl_start_x = .;
  } > SRAMX_S AT > OVLSTORE

  .ovl_start_4 : ALIGN(4)
  {
    __sovl_start_4 = .;
    *(.text.*17longfred_rtl8852b4fwdl*)
    *(.text.*17longfred_rtl8852b5power*)
    *(.text.*17longfred_rtl8852b4dmac*)
    *(.text.*17longfred_rtl8852b3rfk*)
    . = ALIGN(4);
    __eovl_start_4 = .;
  } > SRAM4_S AT > OVLSTORE

  .ovl_run_x : ALIGN(4)
  {
    __sovl_run_x = .;
    *(.text.*17longfred_rtl8852b4chip*)
    *(.text.*17longfred_rtl8852b4tssi*)
    *(.text.*17longfred_rtl8852b3iqk*)
    *(.text.*17longfred_rtl8852b7channel*)
    . = ALIGN(4);
    __eovl_run_x = .;
  } > SRAMX AT > OVLSTORE

  .ovl_run_4 : ALIGN(4)
  {
    __sovl_run_4 = .;
    *(.text.*17longfred_rtl8852b3dpk*)
    *(.text.*17longfred_rtl8852b4role*)
    . = ALIGN(4);
    __eovl_run_4 = .;
  } > SRAM4 AT > OVLSTORE
}
INSERT BEFORE .text;
