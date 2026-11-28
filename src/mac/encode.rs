//! H.264 and HEVC MP4s through `AVAssetWriter`, shaped like Windows' `encode::Mp4` (`frame`,
//! `audio`, `finish`): one keyframe a second, no frame reordering, AAC sound at 48 kHz in stereo.
//! For saving a GIF as an MP4 (`gallery::player::convert`) and for recordings. Filled in by P4.
