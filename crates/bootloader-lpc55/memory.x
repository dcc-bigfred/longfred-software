/* LongFred v1b bootloader (plan v1b §10.2): internal flash 0x0..0x4000;
 * the application (embassy-boot ACTIVE) follows at 0x4000. */
MEMORY
{
  FLASH : ORIGIN = 0x00000000, LENGTH = 16K
  RAM   : ORIGIN = 0x20000000, LENGTH = 64K
}
