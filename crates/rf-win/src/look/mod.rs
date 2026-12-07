//! Hızlı Bakış (QuickLook) için sistem geneli parçalar: tuş süzgeci, kanca, hedef pencere.

#[cfg(windows)]
pub mod keys;
#[cfg(windows)]
pub mod target;
#[cfg(windows)]
pub mod hook;
#[cfg(windows)]
pub mod win;
pub mod decode;
#[cfg(windows)]
pub mod pdf;
