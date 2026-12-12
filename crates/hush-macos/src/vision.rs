//! Text read from a window's pixels, for apps that draw their own interface.
//!
//! An app built on a GPU toolkit (egui, games, many editors) can show a full
//! interface while exposing almost nothing to Accessibility: FilmCraft, a
//! Premiere-style editor, lists a search field and a slider. Everything else
//! (panels, tabs, timecodes, clips) exists only as pixels. Apple's on-device
//! text recognition reads them: in fast mode, about 70 labels from a
//! 1600x980 window in 30 ms (macOS 27.2; accurate mode fails there with an
//! inference-engine error).
//!
//! This file only captures the picture and recognizes its text; the shared
//! reader (`hush_core::reader`) does the rest, the same on every platform.
//!
//! The picture is read at twice the window's size in points: on a 1x display
//! (Hush's lane is one) small interface text is too few pixels tall for fast
//! recognition; doubling it took FilmCraft from 61 mostly misspelled labels
//! to 72 mostly right ones.

use std::sync::{Arc, Mutex};

use hush_core::pixels::Gray;
use hush_core::reader::{Read, Reader, Recognizer, TextLine, Word};
use hush_core::{Error, Rect, Result};
use objc2::rc::Retained;
use objc2::{AnyThread, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRecognizedTextObservation,
    VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel,
};

use crate::capture;

/// Each window's own reader, holding its last read, which the next read
/// builds on. One per window, so reading one window never waits on another.
static READERS: Mutex<Vec<(u32, Arc<Mutex<Reader>>)>> = Mutex::new(Vec::new());

/// Windows whose reader is kept.
const KEPT: usize = 16;

fn reader_for(window_id: u32) -> Arc<Mutex<Reader>> {
    let mut readers = READERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(at) = readers.iter().position(|(id, _)| *id == window_id) {
        let entry = readers.remove(at);
        let reader = Arc::clone(&entry.1);
        readers.push(entry);
        return reader;
    }
    let reader = Arc::new(Mutex::new(Reader::default()));
    readers.push((window_id, Arc::clone(&reader)));
    let excess = readers.len().saturating_sub(KEPT);
    readers.drain(..excess);
    reader
}

/// What the window's pixels show.
pub(crate) fn read(window_id: u32, frame: Rect) -> Result<Read> {
    let (width, height) = ((frame.w * 2.0) as usize, (frame.h * 2.0) as usize);
    capture::with_picture(window_id, width, height, |image, gray| {
        let picture = Gray::new(width, height, gray)
            .ok_or_else(|| Error::Failed("the window's picture came back short".into()))?;
        let reader = reader_for(window_id);
        let mut reader = reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reader.read(
            u64::from(window_id),
            &picture,
            2,
            &Vision {
                image,
                width,
                height,
            },
        )
    })?
}

/// Apple's text recognition on one captured picture.
struct Vision<'a> {
    image: &'a CGImage,
    width: usize,
    height: usize,
}

impl Recognizer for Vision<'_> {
    fn recognize(&self, band: Option<(usize, usize)>) -> Result<Vec<TextLine>> {
        let (width, height) = (self.width as f64, self.height as f64);
        // Vision's boxes are normalized to the region it read, origin at the
        // bottom left.
        let region = band.map(|(top, bottom)| CGRect {
            origin: CGPoint {
                x: 0.0,
                y: 1.0 - bottom as f64 / height,
            },
            size: CGSize {
                width: 1.0,
                height: (bottom - top) as f64 / height,
            },
        });
        let pixels = |b: CGRect| {
            let b = match region {
                Some(r) => CGRect {
                    origin: CGPoint {
                        x: r.origin.x + b.origin.x * r.size.width,
                        y: r.origin.y + b.origin.y * r.size.height,
                    },
                    size: CGSize {
                        width: b.size.width * r.size.width,
                        height: b.size.height * r.size.height,
                    },
                },
                None => b,
            };
            Rect {
                x: b.origin.x * width,
                y: (1.0 - b.origin.y - b.size.height) * height,
                w: b.size.width * width,
                h: b.size.height * height,
            }
        };
        let mut lines = Vec::new();
        for observation in recognize(self.image, region)? {
            let Some(best) = observation.topCandidates(1).firstObject() else {
                continue;
            };
            lines.push(TextLine {
                // SAFETY: a plain getter on a live observation.
                frame: pixels(unsafe { observation.boundingBox() }),
                words: words(&best)
                    .into_iter()
                    .map(|(text, b)| Word {
                        text,
                        frame: pixels(b),
                    })
                    .collect(),
            });
        }
        Ok(lines)
    }
}

/// Fast text recognition on `image`, or on `region` of it, without language
/// correction (interface text is codes and numbers as much as words).
fn recognize(
    image: &CGImage,
    region: Option<CGRect>,
) -> Result<Vec<Retained<VNRecognizedTextObservation>>> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Fast);
    request.setUsesLanguageCorrection(false);
    if let Some(region) = region {
        // SAFETY: a normalized rectangle inside the image.
        unsafe { request.setRegionOfInterest(region) };
    }
    // SAFETY: a live image and an empty options dictionary.
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            image,
            &NSDictionary::new(),
        )
    };
    let as_request: Retained<VNRequest> =
        Retained::into_super(Retained::into_super(request.clone()));
    handler
        .performRequests_error(&NSArray::from_retained_slice(&[as_request]))
        .map_err(|e| Error::Failed(format!("text recognition failed: {e}")))?;
    Ok(request.results().map(|r| r.to_vec()).unwrap_or_default())
}

/// Each word of a recognized line with its normalized box. Vision returns
/// one line for labels that sit close together (the clips of a timeline),
/// and only the word boxes show where one label ends and the next begins.
fn words(text: &VNRecognizedText) -> Vec<(String, CGRect)> {
    let string = text.string().to_string();
    let mut out = Vec::new();
    let mut offset = 0usize; // in UTF-16 units, as NSRange counts
    for piece in string.split(' ') {
        let length = piece.encode_utf16().count();
        if !piece.is_empty() {
            let range = NSRange::new(offset, length);
            // SAFETY: `boundingBoxForRange:error:` takes an NSRange inside the
            // string and returns a rectangle observation or nil.
            let box_: Option<Retained<VNRectangleObservation>> = unsafe {
                msg_send![text, boundingBoxForRange: range, error: std::ptr::null_mut::<*mut NSError>()]
            };
            if let Some(b) = box_ {
                // SAFETY: a plain getter on a live observation.
                out.push((piece.to_owned(), unsafe { b.boundingBox() }));
            }
        }
        offset += length + 1;
    }
    out
}
