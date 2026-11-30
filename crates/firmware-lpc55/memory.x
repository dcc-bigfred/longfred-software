/* LongFred v1b — LPC55S69 core 0 (plan v1b §5.3, §10.2).
 *
 * Until the embassy-boot bootloader exists (W9) the application starts at 0x0
 * so ROM ISP / SWD images boot directly. With the bootloader: ORIGIN 0x8000,
 * LENGTH 0x95000 (ACTIVE partition).
 * Flash ends below the protected flash region (PFR) [DO WERYFIKACJI w UM11126].
 */
MEMORY
{
  FLASH : ORIGIN = 0x00000000, LENGTH = 0x9D000
  /* SRAM0..3 (4 x 64 KiB, contiguous). SRAM4 (16 KiB) and USB RAM (16 KiB) are
   * kept for the USB1 host buffers (W1). */
  RAM   : ORIGIN = 0x20000000, LENGTH = 256K
}
