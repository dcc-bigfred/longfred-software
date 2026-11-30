//! Which files the `LFAB` container must carry for an AIC8800DC/DW dongle
//! (the bring-up itself is [`crate::dw`]). Names as in the Linux driver's
//! `fw/aic8800DC/` directory.

/// U02 chips (`chip_sub_id == 1`).
pub const DCDW_U02: [&str; 3] = [
    "fmacfw_patch_8800dc_u02.bin",
    "fmacfw_patch_tbl_8800dc_u02.bin",
    "fmacfw_calib_8800dc_u02.bin",
];

/// "H" U02 chips (`chip_sub_id == 2`).
pub const DCDW_H_U02: [&str; 3] = [
    "fmacfw_patch_8800dc_h_u02.bin",
    "fmacfw_patch_tbl_8800dc_h_u02.bin",
    "fmacfw_calib_8800dc_h_u02.bin",
];

/// Optional: transmit power / crystal settings.
pub const DW_USERCONFIG: &str = "aic_userconfig_8800dw.txt";

/// Everything a DW container should hold (the revision is only known after
/// the dongle answers, so both sets are uploaded; ~140 KB in total).
pub fn dw_container_files() -> impl Iterator<Item = &'static str> {
    DCDW_U02
        .into_iter()
        .chain(DCDW_H_U02)
        .chain(core::iter::once(DW_USERCONFIG))
}
