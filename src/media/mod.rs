//! Pictures that move: an STL model to orbit, drawn on a
//! [`crate::term::Canvas`]. Nothing here writes to a terminal; the host presents the canvas.

pub mod math3d;
pub mod raster;
pub mod stl;
pub mod stlview;

pub use stlview::StlViewer;
