use bevy::asset::RenderAssetUsages;
use bevy::camera::{RenderTarget, Viewport};
use bevy::image::{Image, ImageSampler};
use bevy::input::mouse::{MouseMotion, MouseScrollUnit, MouseWheel};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::text::FontSize;
use bevy::ui::{UiGlobalTransform, UiSystems};
use bevy::ui_widgets::{Activate, Button, observe};
use bevy::window::{PrimaryWindow, WindowRef};
use bincode::{Decode, Encode};
use clap::Parser;
use genesis_components::debug::{CopySpriteAttributesResult, SpriteAttributeEntry};
use genesis_components::vdp::debug::BackgroundPlane;
use genesis_config::{GenesisButton, GenesisEmulatorConfig, GenesisInputs};
use genesis_core::api::{GenesisEmulator, GenesisHardware};
use jgenesis_common::frontend::{
    AudioOutput, Color as GenesisColor, ConstantInputPoller, EmulatorTrait, FrameSize,
    RenderFrameOptions, Renderer, SaveWriter, TickEffect,
};
use sdl3::AudioSubsystem;
use sdl3::audio::{AudioCallback, AudioFormat, AudioSpec, AudioStream, AudioStreamWithCallback};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::Duration;

const AUDIO_BUFFER_LEN: usize = 16;
const AUDIO_QUEUE_TARGET: usize = 2048;
const CARD_COLLECTION_MAGIC: &[u8] = b"JGCARDS2";
const SANDBOX_LAYOUT_MAGIC_V1: &[u8] = b"JGSANDBOX1";
const SANDBOX_LAYOUT_MAGIC: &[u8] = b"JGSANDBOX2";
const SANDBOX_CARD_WIDTH: f32 = 76.0;
const SANDBOX_CARD_HEIGHT: f32 = 100.0;
const MAX_SANDBOX_OBJECTS: usize = 128;
const SANDBOX_MIN_X: f32 = -900.0;
const SANDBOX_MAX_X: f32 = 900.0;
const SANDBOX_MIN_Y: f32 = -780.0;
const SANDBOX_MAX_Y: f32 = 780.0;
const SANDBOX_MIN_Z: f32 = -420.0;
const SANDBOX_MAX_Z: f32 = 420.0;

#[derive(Debug, Parser)]
#[command(about = "Play a Genesis ROM and collect its sprites as cards")]
struct Args {
    #[arg(value_name = "ROM")]
    rom_path: PathBuf,
}

#[derive(Resource)]
struct ScreenTexture {
    image: Handle<Image>,
    frame_size: FrameSize,
}

#[derive(Resource)]
struct RomWorldTextures {
    plane_a: Handle<Image>,
    plane_b: Handle<Image>,
}

#[derive(Resource, Default, Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct CardCollection {
    cards: Vec<SpriteCard>,
}

#[derive(Resource, Clone, Debug, Default, Encode, Decode, PartialEq)]
struct SandboxLayout {
    placements: Vec<SandboxPlacement>,
}

#[derive(Clone, Copy, Debug, Encode, Decode, PartialEq)]
struct SandboxPlacement {
    card_index: u32,
    x: f32,
    y: f32,
    z: f32,
    velocity_x: f32,
    velocity_y: f32,
    velocity_z: f32,
}

#[derive(Encode, Decode)]
struct LegacySandboxLayout {
    placements: Vec<LegacySandboxPlacement>,
}

#[derive(Encode, Decode)]
struct LegacySandboxPlacement {
    card_index: u32,
    x: f32,
    y: f32,
    velocity_x: f32,
    velocity_y: f32,
}

#[derive(Resource, Default)]
struct SandboxDirty(bool);

#[derive(Resource)]
struct SandboxScenePath(PathBuf);

#[derive(Component)]
struct ScoreText;

#[derive(Component)]
struct StatusText;

#[derive(Component)]
struct CardGallery;

#[derive(Component)]
struct CardWidget {
    card_index: usize,
}

#[derive(Component)]
struct CardClassificationLabel {
    card_index: usize,
}

#[derive(Component)]
struct ScrollToBottom;

#[derive(Component)]
struct GameDisplay;

#[derive(Component)]
struct EmulatorDebugText;

#[derive(Component)]
struct EmulatorDebugWindow;

#[derive(Component)]
struct EmulatorDebugViewport;

#[derive(Component)]
struct SandboxWindow;

#[derive(Component)]
struct SandboxCamera;

#[derive(Component)]
struct SandboxWorldWindow;

#[derive(Component)]
struct SandboxWorldCamera;

#[derive(Component)]
struct SandboxCanvas;

#[derive(Component)]
struct SandboxCardLibrary;

#[derive(Component)]
struct SandboxLibraryCard {
    card_index: usize,
    material: Handle<StandardMaterial>,
}

#[derive(Component)]
struct SandboxObject {
    placement_index: usize,
}

#[derive(Component)]
struct SandboxCardBorder {
    card_index: usize,
}

#[derive(Component)]
struct SandboxClearButton;

#[derive(Component)]
struct SandboxStatusText;

#[derive(Resource, Clone, Copy)]
struct SandboxMapRoot([Entity; 2]);

#[derive(Component)]
struct SandboxMapMarker(SandboxMapMarkerKind);

#[derive(Clone, Copy)]
enum SandboxMapMarkerKind {
    Camera,
    Card(usize),
}

#[derive(Clone, Copy)]
struct SandboxDrag {
    entity: Entity,
    placement_index: usize,
    pointer_offset: Vec3,
    plane_origin: Vec3,
}

#[derive(Default)]
struct SandboxFlyState {
    yaw: f32,
    pitch: f32,
}

#[derive(Resource, Clone)]
struct SandboxRenderAssets {
    card_border_mesh: Handle<Mesh>,
    card_background_mesh: Handle<Mesh>,
    card_art_mesh: Handle<Mesh>,
    card_badge_mesh: Handle<Mesh>,
    world_backdrop_mesh: Handle<Mesh>,
    world_x_rail_mesh: Handle<Mesh>,
    world_y_rail_mesh: Handle<Mesh>,
    world_z_rail_mesh: Handle<Mesh>,
    world_star_mesh: Handle<Mesh>,
    text_border_material: Handle<StandardMaterial>,
    number_border_material: Handle<StandardMaterial>,
    art_border_material: Handle<StandardMaterial>,
    card_background_material: Handle<StandardMaterial>,
    world_frame_material: Handle<StandardMaterial>,
    world_grid_material: Handle<StandardMaterial>,
    world_backdrop_material: Handle<StandardMaterial>,
    world_star_material: Handle<StandardMaterial>,
}

impl SandboxRenderAssets {
    fn border_material(&self, kind: CardKind) -> Handle<StandardMaterial> {
        match kind {
            CardKind::Text => self.text_border_material.clone(),
            CardKind::Number => self.number_border_material.clone(),
            CardKind::Artwork => self.art_border_material.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Encode, Decode, PartialEq, Eq)]
enum CardKind {
    Text,
    Number,
    Artwork,
}

impl CardKind {
    fn label(self) -> &'static str {
        match self {
            Self::Text => "TEXT",
            Self::Number => "NUMBER",
            Self::Artwork => "ART",
        }
    }

    fn border_color(self) -> Color {
        match self {
            Self::Text => Color::srgb(0.95, 0.35, 0.68),
            Self::Number => Color::srgb(0.28, 0.78, 0.96),
            Self::Artwork => Color::srgb(0.95, 0.72, 0.25),
        }
    }
}

#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct SpriteCard {
    tile_number: u16,
    width: u32,
    height: u32,
    artwork: Vec<u8>,
    manual_classification: Option<CardKind>,
}

impl SpriteCard {
    fn has_same_artwork(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.artwork == other.artwork
    }

    fn classification(&self) -> CardKind {
        self.manual_classification.unwrap_or_else(|| detect_card_kind(self))
    }

    fn classification_label(&self) -> String {
        let source = if self.manual_classification.is_some() { "MANUAL" } else { "AUTO" };
        format!("{} {source}", self.classification().label())
    }

    fn cycle_manual_classification(&mut self) {
        self.manual_classification = match self.manual_classification {
            Some(CardKind::Text) => Some(CardKind::Number),
            Some(CardKind::Number) => Some(CardKind::Artwork),
            Some(CardKind::Artwork) => None,
            None => Some(CardKind::Text),
        };
    }
}

#[derive(Encode, Decode)]
struct LegacyCardCollection {
    cards: Vec<LegacySpriteCard>,
}

#[derive(Encode, Decode)]
struct LegacySpriteCard {
    tile_number: u16,
    width: u32,
    height: u32,
    artwork: Vec<u8>,
}

const PIXEL_FONT_3X5: &[(char, [&str; 5])] = &[
    ('0', ["111", "101", "101", "101", "111"]),
    ('1', ["010", "110", "010", "010", "111"]),
    ('2', ["110", "001", "010", "100", "111"]),
    ('3', ["110", "001", "010", "001", "110"]),
    ('4', ["101", "101", "111", "001", "001"]),
    ('5', ["111", "100", "110", "001", "110"]),
    ('6', ["011", "100", "110", "101", "010"]),
    ('7', ["111", "001", "010", "010", "010"]),
    ('8', ["010", "101", "010", "101", "010"]),
    ('9', ["010", "101", "011", "001", "110"]),
    ('A', ["010", "101", "111", "101", "101"]),
    ('B', ["110", "101", "110", "101", "110"]),
    ('C', ["011", "100", "100", "100", "011"]),
    ('D', ["110", "101", "101", "101", "110"]),
    ('E', ["111", "100", "110", "100", "111"]),
    ('F', ["111", "100", "110", "100", "100"]),
    ('G', ["011", "100", "101", "101", "011"]),
    ('H', ["101", "101", "111", "101", "101"]),
    ('I', ["111", "010", "010", "010", "111"]),
    ('J', ["001", "001", "001", "101", "010"]),
    ('K', ["101", "101", "110", "101", "101"]),
    ('L', ["100", "100", "100", "100", "111"]),
    ('M', ["101", "111", "111", "101", "101"]),
    ('N', ["101", "111", "111", "111", "101"]),
    ('O', ["010", "101", "101", "101", "010"]),
    ('P', ["110", "101", "110", "100", "100"]),
    ('Q', ["010", "101", "101", "111", "011"]),
    ('R', ["110", "101", "110", "101", "101"]),
    ('S', ["011", "100", "010", "001", "110"]),
    ('T', ["111", "010", "010", "010", "010"]),
    ('U', ["101", "101", "101", "101", "111"]),
    ('V', ["101", "101", "101", "101", "010"]),
    ('W', ["101", "101", "111", "111", "101"]),
    ('X', ["101", "101", "010", "101", "101"]),
    ('Y', ["101", "101", "010", "010", "010"]),
    ('Z', ["111", "001", "010", "100", "111"]),
];

const PIXEL_FONT_5X7: &[(char, [&str; 7])] = &[
    ('0', ["01110", "10001", "10011", "10101", "11001", "10001", "01110"]),
    ('1', ["00100", "01100", "00100", "00100", "00100", "00100", "01110"]),
    ('2', ["01110", "10001", "00001", "00010", "00100", "01000", "11111"]),
    ('3', ["11110", "00001", "00001", "01110", "00001", "00001", "11110"]),
    ('4', ["00010", "00110", "01010", "10010", "11111", "00010", "00010"]),
    ('5', ["11111", "10000", "10000", "11110", "00001", "00001", "11110"]),
    ('6', ["01110", "10000", "10000", "11110", "10001", "10001", "01110"]),
    ('7', ["11111", "00001", "00010", "00100", "01000", "01000", "01000"]),
    ('8', ["01110", "10001", "10001", "01110", "10001", "10001", "01110"]),
    ('9', ["01110", "10001", "10001", "01111", "00001", "00001", "01110"]),
    ('A', ["01110", "10001", "10001", "11111", "10001", "10001", "10001"]),
    ('B', ["11110", "10001", "10001", "11110", "10001", "10001", "11110"]),
    ('C', ["01111", "10000", "10000", "10000", "10000", "10000", "01111"]),
    ('D', ["11110", "10001", "10001", "10001", "10001", "10001", "11110"]),
    ('E', ["11111", "10000", "10000", "11110", "10000", "10000", "11111"]),
    ('F', ["11111", "10000", "10000", "11110", "10000", "10000", "10000"]),
    ('G', ["01111", "10000", "10000", "10111", "10001", "10001", "01111"]),
    ('H', ["10001", "10001", "10001", "11111", "10001", "10001", "10001"]),
    ('I', ["01110", "00100", "00100", "00100", "00100", "00100", "01110"]),
    ('J', ["00111", "00010", "00010", "00010", "10010", "10010", "01100"]),
    ('K', ["10001", "10010", "10100", "11000", "10100", "10010", "10001"]),
    ('L', ["10000", "10000", "10000", "10000", "10000", "10000", "11111"]),
    ('M', ["10001", "11011", "10101", "10101", "10001", "10001", "10001"]),
    ('N', ["10001", "11001", "10101", "10011", "10001", "10001", "10001"]),
    ('O', ["01110", "10001", "10001", "10001", "10001", "10001", "01110"]),
    ('P', ["11110", "10001", "10001", "11110", "10000", "10000", "10000"]),
    ('Q', ["01110", "10001", "10001", "10001", "10101", "10010", "01101"]),
    ('R', ["11110", "10001", "10001", "11110", "10100", "10010", "10001"]),
    ('S', ["01111", "10000", "10000", "01110", "00001", "00001", "11110"]),
    ('T', ["11111", "00100", "00100", "00100", "00100", "00100", "00100"]),
    ('U', ["10001", "10001", "10001", "10001", "10001", "10001", "01110"]),
    ('V', ["10001", "10001", "10001", "10001", "10001", "01010", "00100"]),
    ('W', ["10001", "10001", "10001", "10101", "10101", "10101", "01010"]),
    ('X', ["10001", "10001", "01010", "00100", "01010", "10001", "10001"]),
    ('Y', ["10001", "10001", "01010", "00100", "00100", "00100", "00100"]),
    ('Z', ["11111", "00001", "00010", "00100", "01000", "10000", "11111"]),
];

fn detect_card_kind(card: &SpriteCard) -> CardKind {
    let width = card.width as usize;
    let height = card.height as usize;
    let Some(expected_len) = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4))
    else {
        return CardKind::Artwork;
    };
    if width == 0 || height == 0 || card.artwork.len() != expected_len {
        return CardKind::Artwork;
    }

    let pixel_count = width * height;
    let has_transparency = card.artwork.chunks_exact(4).any(|pixel| pixel[3] == 0);
    let mut foreground = vec![false; pixel_count];
    if has_transparency {
        for (foreground, pixel) in foreground.iter_mut().zip(card.artwork.chunks_exact(4)) {
            *foreground = pixel[3] != 0;
        }
    } else {
        let mut color_counts = HashMap::new();
        for pixel in card.artwork.chunks_exact(4) {
            let color = [pixel[0], pixel[1], pixel[2], pixel[3]];
            *color_counts.entry(color).or_insert(0) += 1;
        }
        let Some(background_color) =
            color_counts.into_iter().max_by_key(|(_, count)| *count).map(|(color, _)| color)
        else {
            return CardKind::Artwork;
        };
        for (foreground, pixel) in foreground.iter_mut().zip(card.artwork.chunks_exact(4)) {
            *foreground = pixel != background_color;
        }
    }

    let mut occupied_columns = vec![false; width];
    for y in 0..height {
        for (x, occupied) in occupied_columns.iter_mut().enumerate() {
            *occupied |= foreground[y * width + x];
        }
    }

    let mut glyphs = Vec::new();
    let mut x = 0;
    while x < width {
        if !occupied_columns[x] {
            x += 1;
            continue;
        }

        let left = x;
        while x < width && occupied_columns[x] {
            x += 1;
        }
        let right = x;

        let mut top = height;
        let mut bottom = 0;
        for glyph_x in left..right {
            for y in 0..height {
                if foreground[y * width + glyph_x] {
                    top = top.min(y);
                    bottom = bottom.max(y + 1);
                }
            }
        }

        let glyph_width = right - left;
        let glyph_height = bottom - top;
        let glyph = if glyph_height >= 4 && glyph_width <= glyph_height {
            recognize_pixel_glyph(&foreground, width, left, right, top, bottom)
        } else {
            None
        };
        glyphs.push((glyph, top, bottom));
    }

    let recognized: Vec<_> = glyphs.iter().filter_map(|(glyph, _, _)| *glyph).collect();
    if recognized.is_empty() || recognized.len() * 5 < glyphs.len() * 4 {
        return CardKind::Artwork;
    }

    let top = glyphs.iter().map(|(_, top, _)| *top).min().unwrap_or(0);
    let bottom = glyphs.iter().map(|(_, _, bottom)| *bottom).max().unwrap_or(0);
    let tallest_glyph = glyphs.iter().map(|(_, top, bottom)| bottom - top).max().unwrap_or(0);
    if tallest_glyph == 0 || bottom - top > tallest_glyph + tallest_glyph / 3 {
        return CardKind::Artwork;
    }

    let digit_count = recognized.iter().filter(|glyph| glyph.is_ascii_digit()).count();
    if digit_count == recognized.len() && recognized.len() == glyphs.len() {
        CardKind::Number
    } else if recognized.iter().any(|glyph| glyph.is_ascii_alphabetic()) {
        CardKind::Text
    } else {
        CardKind::Artwork
    }
}

fn recognize_pixel_glyph(
    foreground: &[bool],
    image_width: usize,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
) -> Option<char> {
    let small = normalize_glyph::<3, 5>(foreground, image_width, left, right, top, bottom);
    let large = normalize_glyph::<5, 7>(foreground, image_width, left, right, top, bottom);
    let small_match = match_pixel_glyph(&small, PIXEL_FONT_3X5, 3);
    let large_match = match_pixel_glyph(&large, PIXEL_FONT_5X7, 8);

    match (small_match, large_match) {
        (Some((small_character, small_error)), Some((large_character, large_error))) => {
            if small_character == large_character {
                Some(small_character)
            } else {
                let small_score = small_error * 35;
                let large_score = large_error * 15;
                if large_score <= small_score {
                    Some(large_character)
                } else {
                    Some(small_character)
                }
            }
        }
        (Some((character, _)), None) | (None, Some((character, _))) => Some(character),
        (None, None) => None,
    }
}

fn normalize_glyph<const WIDTH: usize, const HEIGHT: usize>(
    foreground: &[bool],
    image_width: usize,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
) -> [[bool; WIDTH]; HEIGHT] {
    let mut normalized = [[false; WIDTH]; HEIGHT];
    let glyph_width = right - left;
    let glyph_height = bottom - top;

    for (row, output_row) in normalized.iter_mut().enumerate() {
        let y_start = top + row * glyph_height / HEIGHT;
        let y_end =
            (top + ((row + 1) * glyph_height).div_ceil(HEIGHT)).max(y_start + 1).min(bottom);
        for (column, output_pixel) in output_row.iter_mut().enumerate() {
            let x_start = left + column * glyph_width / WIDTH;
            let x_end =
                (left + ((column + 1) * glyph_width).div_ceil(WIDTH)).max(x_start + 1).min(right);
            let mut occupied = 0;
            let mut total = 0;
            for y in y_start..y_end {
                for x in x_start..x_end {
                    occupied += usize::from(foreground[y * image_width + x]);
                    total += 1;
                }
            }
            *output_pixel = occupied * 2 >= total;
        }
    }

    normalized
}

fn match_pixel_glyph<const WIDTH: usize, const HEIGHT: usize>(
    glyph: &[[bool; WIDTH]; HEIGHT],
    font: &[(char, [&str; HEIGHT])],
    max_mismatches: usize,
) -> Option<(char, usize)> {
    font.iter()
        .map(|(character, pattern)| {
            let mismatches = glyph
                .iter()
                .zip(pattern)
                .flat_map(|(row, pattern_row)| row.iter().zip(pattern_row.bytes()))
                .filter(|(pixel, expected)| **pixel != (*expected == b'1'))
                .count();
            (*character, mismatches)
        })
        .min_by_key(|(_, mismatches)| *mismatches)
        .and_then(|(character, mismatches)| {
            (mismatches <= max_mismatches).then_some((character, mismatches))
        })
}

struct FrameRenderer {
    size: FrameSize,
    pixels: Vec<u8>,
    updated: bool,
}

impl Renderer for FrameRenderer {
    type Err = Infallible;

    fn render_frame(
        &mut self,
        frame_buffer: &[GenesisColor],
        frame_size: FrameSize,
        _frame_timing: jgenesis_common::frontend::FrameTiming,
        _options: RenderFrameOptions,
    ) -> Result<(), Self::Err> {
        self.size = frame_size;
        self.pixels = framebuffer_pixels(frame_buffer, frame_size);
        self.updated = true;
        Ok(())
    }
}

struct SdlAudioCallback {
    state: Arc<Mutex<AudioCallbackState>>,
}

struct AudioCallbackState {
    samples: VecDeque<(f32, f32)>,
    emulator_thread: Thread,
    error: Option<String>,
}

impl AudioCallback<f32> for SdlAudioCallback {
    fn callback(&mut self, stream: &mut AudioStream, requested: i32) {
        if requested <= 0 {
            return;
        }

        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let sample_count = ((requested + 1) / 2) as usize;
        for _ in 0..sample_count {
            let (left, right) = state.samples.pop_front().unwrap_or((0.0, 0.0));
            if let Err(error) = stream.put_data_f32(&[left, right]) {
                log::error!("Failed to write emulator audio samples: {error}");
                state.error = Some(error.to_string());
                state.emulator_thread.unpark();
                break;
            }
        }
        if state.samples.len() <= AUDIO_QUEUE_TARGET {
            state.emulator_thread.unpark();
        }
    }
}

struct SdlAudioOutput {
    _audio_subsystem: AudioSubsystem,
    stream: AudioStreamWithCallback<SdlAudioCallback>,
    state: Arc<Mutex<AudioCallbackState>>,
    stream_started: bool,
    pending_samples: Vec<(f32, f32)>,
}

impl SdlAudioOutput {
    fn new() -> anyhow::Result<Self> {
        let sdl = sdl3::init()?;
        let audio_subsystem = sdl.audio()?;
        let state = Arc::new(Mutex::new(AudioCallbackState {
            samples: VecDeque::with_capacity(AUDIO_QUEUE_TARGET),
            emulator_thread: thread::current(),
            error: None,
        }));
        let callback = SdlAudioCallback { state: Arc::clone(&state) };
        let stream = audio_subsystem.open_playback_stream(
            &AudioSpec {
                freq: Some(jgenesis_common::audio::DEFAULT_OUTPUT_FREQUENCY as i32),
                channels: Some(2),
                format: Some(AudioFormat::f32_sys()),
            },
            callback,
        )?;

        Ok(Self {
            _audio_subsystem: audio_subsystem,
            stream,
            state,
            stream_started: false,
            pending_samples: Vec::with_capacity(AUDIO_BUFFER_LEN),
        })
    }
}

impl AudioOutput for SdlAudioOutput {
    type Err = io::Error;

    fn push_sample(&mut self, sample_l: f64, sample_r: f64) -> Result<(), Self::Err> {
        self.pending_samples.push((sample_l as f32, sample_r as f32));
        if self.pending_samples.len() == AUDIO_BUFFER_LEN {
            loop {
                let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(error) = state.error.take() {
                    return Err(io::Error::other(error));
                }
                if state.samples.len() <= AUDIO_QUEUE_TARGET {
                    state.samples.extend(self.pending_samples.drain(..));
                    let should_start =
                        !self.stream_started && state.samples.len() >= AUDIO_QUEUE_TARGET;
                    drop(state);

                    if should_start {
                        self.stream.resume().map_err(io::Error::other)?;
                        self.stream_started = true;
                    }
                    break;
                }

                drop(state);
                thread::park_timeout(Duration::from_secs(1));
            }
        }

        Ok(())
    }
}

struct FileSaveWriter {
    rom_path: PathBuf,
}

impl FileSaveWriter {
    fn path_for(&self, extension: &str) -> PathBuf {
        self.rom_path.with_extension(extension)
    }

    fn card_collection_path(&self) -> PathBuf {
        let mut path = self.rom_path.as_os_str().to_os_string();
        path.push(".cards");
        PathBuf::from(path)
    }

    fn load_card_collection(&self) -> Result<CardCollection, io::Error> {
        let bytes = fs::read(self.card_collection_path())?;
        decode_card_collection(&bytes)
    }

    fn persist_card_collection(&self, collection: &CardCollection) -> Result<(), io::Error> {
        let bytes = encode_card_collection(collection)?;
        fs::write(self.card_collection_path(), bytes)
    }

    fn sandbox_layout_path(&self) -> PathBuf {
        let mut path = self.rom_path.as_os_str().to_os_string();
        path.push(".sandbox");
        PathBuf::from(path)
    }

    fn load_sandbox_layout(&self) -> Result<SandboxLayout, io::Error> {
        decode_sandbox_layout(&fs::read(self.sandbox_layout_path())?)
    }
}

fn decode_card_collection(bytes: &[u8]) -> Result<CardCollection, io::Error> {
    let config = bincode::config::standard();
    if let Some(payload) = bytes.strip_prefix(CARD_COLLECTION_MAGIC) {
        return bincode::decode_from_slice(payload, config)
            .map(|(collection, _)| collection)
            .map_err(io::Error::other);
    }

    let (legacy, _) = bincode::decode_from_slice::<LegacyCardCollection, _>(bytes, config)
        .map_err(io::Error::other)?;
    Ok(CardCollection {
        cards: legacy
            .cards
            .into_iter()
            .map(|card| SpriteCard {
                tile_number: card.tile_number,
                width: card.width,
                height: card.height,
                artwork: card.artwork,
                manual_classification: None,
            })
            .collect(),
    })
}

fn encode_card_collection(collection: &CardCollection) -> Result<Vec<u8>, io::Error> {
    let mut bytes = CARD_COLLECTION_MAGIC.to_vec();
    bytes.extend(
        bincode::encode_to_vec(collection, bincode::config::standard())
            .map_err(io::Error::other)?,
    );
    Ok(bytes)
}

fn decode_sandbox_layout(bytes: &[u8]) -> Result<SandboxLayout, io::Error> {
    let config = bincode::config::standard();
    let layout = if let Some(payload) = bytes.strip_prefix(SANDBOX_LAYOUT_MAGIC) {
        let (layout, _): (SandboxLayout, usize) =
            bincode::decode_from_slice(payload, config).map_err(io::Error::other)?;
        layout
    } else if let Some(payload) = bytes.strip_prefix(SANDBOX_LAYOUT_MAGIC_V1) {
        let (legacy, _): (LegacySandboxLayout, usize) =
            bincode::decode_from_slice(payload, config).map_err(io::Error::other)?;
        SandboxLayout {
            placements: legacy
                .placements
                .into_iter()
                .map(|placement| SandboxPlacement {
                    card_index: placement.card_index,
                    x: placement.x + SANDBOX_CARD_WIDTH * 0.5 - 418.0,
                    y: 380.0 - placement.y - SANDBOX_CARD_HEIGHT * 0.5,
                    z: 0.0,
                    velocity_x: placement.velocity_x,
                    velocity_y: -placement.velocity_y,
                    velocity_z: 0.0,
                })
                .collect(),
        }
    } else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid sandbox layout header"));
    };

    if layout.placements.iter().any(|placement| {
        !placement.x.is_finite()
            || !placement.y.is_finite()
            || !placement.z.is_finite()
            || !placement.velocity_x.is_finite()
            || !placement.velocity_y.is_finite()
            || !placement.velocity_z.is_finite()
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sandbox layout contains non-finite positions or velocities",
        ));
    }
    if layout.placements.len() > MAX_SANDBOX_OBJECTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sandbox layout exceeds the maximum object count",
        ));
    }

    Ok(layout)
}

fn encode_sandbox_layout(layout: &SandboxLayout) -> Result<Vec<u8>, io::Error> {
    let mut bytes = SANDBOX_LAYOUT_MAGIC.to_vec();
    bytes.extend(
        bincode::encode_to_vec(layout, bincode::config::standard()).map_err(io::Error::other)?,
    );
    Ok(bytes)
}

impl SaveWriter for FileSaveWriter {
    type Err = io::Error;

    fn load_bytes(&mut self, extension: &str) -> Result<Vec<u8>, Self::Err> {
        fs::read(self.path_for(extension))
    }

    fn persist_bytes(&mut self, extension: &str, bytes: &[u8]) -> Result<(), Self::Err> {
        fs::write(self.path_for(extension), bytes)
    }

    fn load_serialized<D: bincode::Decode<()>>(&mut self, extension: &str) -> Result<D, Self::Err> {
        let bytes = self.load_bytes(extension)?;
        bincode::decode_from_slice(&bytes, bincode::config::standard())
            .map(|(decoded, _)| decoded)
            .map_err(io::Error::other)
    }

    fn persist_serialized<E: bincode::Encode>(
        &mut self,
        extension: &str,
        data: E,
    ) -> Result<(), Self::Err> {
        let bytes =
            bincode::encode_to_vec(data, bincode::config::standard()).map_err(io::Error::other)?;
        self.persist_bytes(extension, &bytes)
    }
}

struct EmulatorRuntime {
    emulator: GenesisEmulator,
    renderer: FrameRenderer,
    audio: SdlAudioOutput,
    inputs: GenesisInputs,
    save_writer: FileSaveWriter,
    error: Option<String>,
}

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let args = Args::parse();
    let rom = fs::read(&args.rom_path)?;

    let mut save_writer = FileSaveWriter { rom_path: args.rom_path.clone() };
    let card_collection = match save_writer.load_card_collection() {
        Ok(collection) => collection,
        Err(error) if error.kind() == io::ErrorKind::NotFound => CardCollection::default(),
        Err(error) => return Err(error.into()),
    };
    let mut sandbox_layout = match save_writer.load_sandbox_layout() {
        Ok(layout) => layout,
        Err(error) if error.kind() == io::ErrorKind::NotFound => SandboxLayout::default(),
        Err(error) => return Err(error.into()),
    };
    let saved_placement_count = sandbox_layout.placements.len();
    sandbox_layout.placements.retain(|placement| {
        let card_exists = (placement.card_index as usize) < card_collection.cards.len();
        if !card_exists {
            log::warn!("Skipping sandbox object referencing missing card {}", placement.card_index);
        }
        card_exists
    });
    let sandbox_layout_needs_save = sandbox_layout.placements.len() != saved_placement_count;
    let sandbox_scene_path = save_writer.sandbox_layout_path();

    let mut emulator = GenesisEmulator::create(
        GenesisHardware::Standalone,
        Some(rom),
        None,
        None,
        GenesisEmulatorConfig::default(),
        &mut save_writer,
    )?;
    let audio = SdlAudioOutput::new()?;

    let mut renderer = FrameRenderer {
        size: FrameSize { width: 320, height: 224 },
        pixels: vec![0; 320 * 224 * 4],
        updated: false,
    };
    emulator.force_render(&mut renderer)?;

    let mut initial_image = image_from_pixels(renderer.size, &renderer.pixels);
    initial_image.sampler = ImageSampler::nearest();
    let vdp_debug_state = emulator.vdp_debug_state();
    let (plane_a_size, plane_a_pixels) =
        vdp_debug_state.background_plane_image(BackgroundPlane::PlaneA);
    let (plane_b_size, plane_b_pixels) =
        vdp_debug_state.background_plane_image(BackgroundPlane::PlaneB);
    let mut plane_a_image = image_from_genesis_colors(plane_a_size, &plane_a_pixels);
    plane_a_image.sampler = ImageSampler::nearest();
    let mut plane_b_image = image_from_genesis_colors(plane_b_size, &plane_b_pixels);
    plane_b_image.sampler = ImageSampler::nearest();

    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: "jgenesis Cards".into(),
            resolution: (1600, 1000).into(),
            ..default()
        }),
        ..default()
    }));
    let screen_texture = app.world_mut().resource_mut::<Assets<Image>>().add(initial_image);
    let plane_a_texture = app.world_mut().resource_mut::<Assets<Image>>().add(plane_a_image);
    let plane_b_texture = app.world_mut().resource_mut::<Assets<Image>>().add(plane_b_image);
    let frame_size = renderer.size;
    app.insert_non_send(EmulatorRuntime {
        emulator,
        renderer,
        audio,
        inputs: GenesisInputs::default(),
        save_writer,
        error: None,
    })
    .insert_resource(ScreenTexture { image: screen_texture, frame_size })
    .insert_resource(RomWorldTextures { plane_a: plane_a_texture, plane_b: plane_b_texture })
    .insert_resource(card_collection)
    .insert_resource(sandbox_layout)
    .insert_resource(SandboxScenePath(sandbox_scene_path.clone()))
    .insert_resource(SandboxDirty(sandbox_layout_needs_save))
    .add_systems(Startup, setup_ui)
    .add_systems(
        Update,
        (
            update_game,
            update_rom_world_textures,
            scroll_card_gallery,
            scroll_emulator_debug_window,
            scroll_sandbox_library,
            resize_sandbox_camera_viewport,
            update_sandbox,
            sync_sandbox_world_camera,
            persist_sandbox_layout,
        )
            .chain(),
    )
    .add_systems(PostUpdate, scroll_to_bottom_after_collect.after(UiSystems::Layout));
    app.run();

    if app.world().resource::<SandboxDirty>().0 {
        let layout = app.world().resource::<SandboxLayout>();
        fs::write(&sandbox_scene_path, encode_sandbox_layout(layout)?)?;
    }

    Ok(())
}

fn create_sandbox_render_assets(
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> SandboxRenderAssets {
    SandboxRenderAssets {
        card_border_mesh: meshes.add(Rectangle::new(SANDBOX_CARD_WIDTH, SANDBOX_CARD_HEIGHT)),
        card_background_mesh: meshes
            .add(Rectangle::new(SANDBOX_CARD_WIDTH - 4.0, SANDBOX_CARD_HEIGHT - 4.0)),
        card_art_mesh: meshes.add(Rectangle::new(56.0, 56.0)),
        card_badge_mesh: meshes.add(Rectangle::new(40.0, 4.0)),
        world_backdrop_mesh: meshes.add(Rectangle::new(
            SANDBOX_MAX_X - SANDBOX_MIN_X + 40.0,
            SANDBOX_MAX_Y - SANDBOX_MIN_Y + 40.0,
        )),
        world_x_rail_mesh: meshes.add(Cuboid::new(SANDBOX_MAX_X - SANDBOX_MIN_X, 2.0, 2.0)),
        world_y_rail_mesh: meshes.add(Cuboid::new(2.0, SANDBOX_MAX_Y - SANDBOX_MIN_Y, 2.0)),
        world_z_rail_mesh: meshes.add(Cuboid::new(2.0, 2.0, SANDBOX_MAX_Z - SANDBOX_MIN_Z)),
        world_star_mesh: meshes.add(Cuboid::new(4.0, 4.0, 4.0)),
        text_border_material: materials.add(sandbox_unlit_material(CardKind::Text.border_color())),
        number_border_material: materials
            .add(sandbox_unlit_material(CardKind::Number.border_color())),
        art_border_material: materials
            .add(sandbox_unlit_material(CardKind::Artwork.border_color())),
        card_background_material: materials
            .add(sandbox_unlit_material(Color::srgb(0.075, 0.09, 0.13))),
        world_frame_material: materials.add(sandbox_unlit_material(Color::srgb(0.16, 0.24, 0.34))),
        world_grid_material: materials.add(sandbox_unlit_material(Color::srgb(0.06, 0.095, 0.15))),
        world_backdrop_material: materials.add(StandardMaterial {
            base_color: Color::srgba(0.025, 0.04, 0.07, 0.78),
            unlit: true,
            cull_mode: None,
            alpha_mode: AlphaMode::Blend,
            ..default()
        }),
        world_star_material: materials.add(sandbox_unlit_material(Color::srgb(0.38, 0.55, 0.84))),
    }
}

fn sandbox_unlit_material(color: Color) -> StandardMaterial {
    StandardMaterial { base_color: color, unlit: true, cull_mode: None, ..default() }
}

fn sandbox_image_material(image: Handle<Image>) -> StandardMaterial {
    StandardMaterial {
        base_color_texture: Some(image),
        unlit: true,
        cull_mode: None,
        alpha_mode: AlphaMode::Blend,
        ..default()
    }
}

fn spawn_sandbox_world(commands: &mut Commands<'_, '_>, assets: &SandboxRenderAssets) {
    let center_x = (SANDBOX_MIN_X + SANDBOX_MAX_X) * 0.5;
    commands.spawn((
        Mesh3d(assets.world_backdrop_mesh.clone()),
        MeshMaterial3d(assets.world_backdrop_material.clone()),
        Transform::from_xyz(center_x, 0.0, SANDBOX_MIN_Z - 8.0),
    ));

    for index in 1..24 {
        let y = SANDBOX_MIN_Y + (SANDBOX_MAX_Y - SANDBOX_MIN_Y) * index as f32 / 8.0;
        commands.spawn((
            Mesh3d(assets.world_x_rail_mesh.clone()),
            MeshMaterial3d(assets.world_grid_material.clone()),
            Transform::from_xyz(center_x, y, SANDBOX_MIN_Z - 4.0),
        ));
        let x = SANDBOX_MIN_X + (SANDBOX_MAX_X - SANDBOX_MIN_X) * index as f32 / 8.0;
        commands.spawn((
            Mesh3d(assets.world_y_rail_mesh.clone()),
            MeshMaterial3d(assets.world_grid_material.clone()),
            Transform::from_xyz(x, 0.0, SANDBOX_MIN_Z - 4.0),
        ));
    }

    for z in [SANDBOX_MIN_Z, SANDBOX_MAX_Z] {
        for y in [SANDBOX_MIN_Y, SANDBOX_MAX_Y] {
            commands.spawn((
                Mesh3d(assets.world_x_rail_mesh.clone()),
                MeshMaterial3d(assets.world_frame_material.clone()),
                Transform::from_xyz(center_x, y, z),
            ));
        }
        for x in [SANDBOX_MIN_X, SANDBOX_MAX_X] {
            commands.spawn((
                Mesh3d(assets.world_y_rail_mesh.clone()),
                MeshMaterial3d(assets.world_frame_material.clone()),
                Transform::from_xyz(x, 0.0, z),
            ));
        }
    }
    for x in [SANDBOX_MIN_X, SANDBOX_MAX_X] {
        for y in [SANDBOX_MIN_Y, SANDBOX_MAX_Y] {
            commands.spawn((
                Mesh3d(assets.world_z_rail_mesh.clone()),
                MeshMaterial3d(assets.world_frame_material.clone()),
                Transform::from_xyz(x, y, (SANDBOX_MIN_Z + SANDBOX_MAX_Z) * 0.5),
            ));
        }
    }

    let mut seed = 0x00C0_FFEE_u32;
    for _ in 0..96 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let x = (seed % 7800) as f32 - 3900.0;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let y = (seed % 6000) as f32 - 3000.0;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let z = -660.0 - (seed % 7800) as f32;
        let scale = 0.5 + (seed % 8) as f32 * 0.2;
        commands.spawn((
            Mesh3d(assets.world_star_mesh.clone()),
            MeshMaterial3d(assets.world_star_material.clone()),
            Transform::from_xyz(x, y, z).with_scale(Vec3::splat(scale)),
        ));
    }
}

fn sandbox_map_position(position: Vec3) -> Vec2 {
    Vec2::new(
        ((position.x - SANDBOX_MIN_X) / (SANDBOX_MAX_X - SANDBOX_MIN_X) * 100.0).clamp(0.0, 100.0),
        ((SANDBOX_MAX_Z - position.z) / (SANDBOX_MAX_Z - SANDBOX_MIN_Z) * 100.0).clamp(0.0, 100.0),
    )
}

fn setup_ui(
    mut commands: Commands<'_, '_>,
    screen: Res<'_, ScreenTexture>,
    rom_world_textures: Res<'_, RomWorldTextures>,
    collection: Res<'_, CardCollection>,
    sandbox_layout: Res<'_, SandboxLayout>,
    mut images: ResMut<'_, Assets<Image>>,
    mut meshes: ResMut<'_, Assets<Mesh>>,
    mut materials: ResMut<'_, Assets<StandardMaterial>>,
) {
    commands.spawn(Camera2d);
    let debug_window = commands
        .spawn(Window {
            title: "jgenesis Emulator Internals".into(),
            resolution: (640, 840).into(),
            ..default()
        })
        .insert(EmulatorDebugWindow)
        .id();
    let debug_camera =
        commands.spawn((Camera2d, RenderTarget::Window(WindowRef::Entity(debug_window)))).id();
    let sandbox_window = commands
        .spawn(Window {
            title: "jgenesis Card Creator Sandbox".into(),
            resolution: (1100, 760).into(),
            ..default()
        })
        .insert(SandboxWindow)
        .id();
    let world_window = commands
        .spawn(Window {
            title: "jgenesis ROM World".into(),
            resolution: (1200, 800).into(),
            ..default()
        })
        .insert(SandboxWorldWindow)
        .id();
    commands.spawn((
        Camera3d::default(),
        Camera {
            order: -1,
            clear_color: ClearColorConfig::Custom(Color::srgb(0.018, 0.028, 0.05)),
            ..default()
        },
        Projection::Perspective(PerspectiveProjection { far: 10_000.0, ..default() }),
        RenderTarget::Window(WindowRef::Entity(sandbox_window)),
        Transform::from_xyz(0.0, 0.0, 900.0).looking_at(Vec3::ZERO, Vec3::Y),
        SandboxCamera,
    ));
    commands.spawn((
        Camera3d::default(),
        Camera {
            order: -1,
            clear_color: ClearColorConfig::Custom(Color::srgb(0.018, 0.028, 0.05)),
            ..default()
        },
        Projection::Perspective(PerspectiveProjection { far: 10_000.0, ..default() }),
        RenderTarget::Window(WindowRef::Entity(world_window)),
        Transform::from_xyz(0.0, 0.0, 900.0).looking_at(Vec3::ZERO, Vec3::Y),
        SandboxWorldCamera,
    ));
    let sandbox_ui_camera = commands
        .spawn((
            Camera2d,
            Camera { order: 0, clear_color: ClearColorConfig::None, ..default() },
            RenderTarget::Window(WindowRef::Entity(sandbox_window)),
        ))
        .id();
    let world_ui_camera = commands
        .spawn((
            Camera2d,
            Camera { order: 0, clear_color: ClearColorConfig::None, ..default() },
            RenderTarget::Window(WindowRef::Entity(world_window)),
        ))
        .id();
    let sandbox_assets = create_sandbox_render_assets(&mut meshes, &mut materials);
    spawn_sandbox_world(&mut commands, &sandbox_assets);
    let rom_background_height = SANDBOX_MAX_Y - SANDBOX_MIN_Y + 40.0;
    let rom_background_width =
        rom_background_height * screen.frame_size.width as f32 / screen.frame_size.height as f32;
    let rom_background_mesh =
        meshes.add(Rectangle::new(rom_background_width, rom_background_height));
    let rom_background_material = materials.add(StandardMaterial {
        base_color_texture: Some(screen.image.clone()),
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        Mesh3d(rom_background_mesh),
        MeshMaterial3d(rom_background_material),
        Transform::from_xyz(0.0, 0.0, SANDBOX_MIN_Z - 7.0),
    ));
    let plane_b_material = materials.add(StandardMaterial {
        base_color_texture: Some(rom_world_textures.plane_b.clone()),
        unlit: true,
        cull_mode: None,
        alpha_mode: AlphaMode::Mask(0.5),
        ..default()
    });
    let plane_a_material = materials.add(StandardMaterial {
        base_color_texture: Some(rom_world_textures.plane_a.clone()),
        unlit: true,
        cull_mode: None,
        alpha_mode: AlphaMode::Mask(0.5),
        ..default()
    });
    commands.spawn((
        Mesh3d(sandbox_assets.world_backdrop_mesh.clone()),
        MeshMaterial3d(plane_b_material),
        Transform::from_xyz(0.0, 0.0, SANDBOX_MIN_Z - 6.0),
    ));
    commands.spawn((
        Mesh3d(sandbox_assets.world_backdrop_mesh.clone()),
        MeshMaterial3d(plane_a_material),
        Transform::from_xyz(0.0, 0.0, SANDBOX_MIN_Z - 5.0),
    ));
    commands.insert_resource(sandbox_assets.clone());

    commands
        .spawn((
            Node {
                width: percent(100),
                height: percent(100),
                min_height: px(0),
                flex_direction: FlexDirection::Column,
                row_gap: px(12),
                padding: UiRect::all(px(18)),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            BackgroundColor(Color::srgb(0.035, 0.047, 0.075)),
            UiTargetCamera(debug_camera),
            ScrollPosition::default(),
            EmulatorDebugViewport,
        ))
        .with_children(|viewport| {
            viewport.spawn((
                Text::new("GENESIS EMULATOR INTERNALS"),
                TextFont { font_size: FontSize::Px(20.0), ..default() },
                TextColor(Color::srgb(0.98, 0.76, 0.33)),
            ));
            viewport.spawn((
                Text::new("Waiting for emulator state..."),
                TextFont { font_size: FontSize::Px(13.0), ..default() },
                TextColor(Color::srgb(0.74, 0.87, 0.82)),
                EmulatorDebugText,
            ));
        });

    let mut sandbox_canvas = None;
    let mut sandbox_library = None;
    let mut sandbox_map = None;
    let mut world_map = None;
    commands
        .spawn((
            Node {
                width: percent(100),
                height: percent(100),
                flex_direction: FlexDirection::Row,
                ..default()
            },
            UiTargetCamera(sandbox_ui_camera),
        ))
        .with_children(|root| {
            sandbox_canvas = Some(
                root.spawn((
                    Node {
                        width: percent(76),
                        height: percent(100),
                        position_type: PositionType::Relative,
                        overflow: Overflow::clip(),
                        ..default()
                    },
                    SandboxCanvas,
                ))
                .with_children(|canvas| {
                    canvas.spawn((
                        Text::new(
                            "CARD CREATOR SANDBOX\nRight-drag: look · WASD: fly · E/Q: rise/dive · Shift: boost\nClick a card to add it; drag cards to guide them.\nThe world map tracks cards and your camera.",
                        ),
                        TextFont { font_size: FontSize::Px(16.0), ..default() },
                        TextColor(Color::srgb(0.78, 0.84, 0.94)),
                        Node {
                            position_type: PositionType::Absolute,
                            left: px(18),
                            top: px(16),
                            ..default()
                        },
                    ));
                })
                .id(),
            );

            root.spawn((
                Node {
                    width: percent(24),
                    height: percent(100),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(10),
                    padding: UiRect::all(px(14)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.09, 0.11, 0.16)),
            ))
            .with_children(|panel| {
                panel.spawn((
                    Text::new("CARD LIBRARY"),
                    TextFont { font_size: FontSize::Px(20.0), ..default() },
                    TextColor(Color::srgb(0.98, 0.76, 0.33)),
                ));
                panel.spawn((
                    Text::new("WORLD MAP"),
                    TextFont { font_size: FontSize::Px(12.0), ..default() },
                    TextColor(Color::srgb(0.74, 0.84, 0.96)),
                ));
                sandbox_map = Some(
                    panel
                        .spawn((
                            Node {
                                width: percent(100),
                                height: px(142),
                                position_type: PositionType::Relative,
                                overflow: Overflow::clip(),
                                border: UiRect::all(px(1)),
                                border_radius: BorderRadius::all(px(4)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.025, 0.035, 0.055)),
                            BorderColor::all(Color::srgb(0.2, 0.27, 0.38)),
                        ))
                        .with_children(|map| {
                            for index in 1..4 {
                                let coordinate = index as f32 * 25.0;
                                map.spawn((
                                    Node {
                                        position_type: PositionType::Absolute,
                                        left: percent(coordinate),
                                        width: px(1),
                                        height: percent(100),
                                        ..default()
                                    },
                                    BackgroundColor(Color::srgb(0.09, 0.12, 0.17)),
                                ));
                                map.spawn((
                                    Node {
                                        position_type: PositionType::Absolute,
                                        top: percent(coordinate),
                                        width: percent(100),
                                        height: px(1),
                                        ..default()
                                    },
                                    BackgroundColor(Color::srgb(0.09, 0.12, 0.17)),
                                ));
                            }
                        })
                        .id(),
                );
                panel.spawn((
                    Text::new("Cards: amber · Camera: blue"),
                    TextFont { font_size: FontSize::Px(10.0), ..default() },
                    TextColor(Color::srgb(0.65, 0.74, 0.86)),
                ));
                panel
                    .spawn((
                        Button,
                        Hovered::default(),
                        SandboxClearButton,
                        observe(clear_sandbox),
                        Node {
                            width: percent(100),
                            height: px(36),
                            justify_content: JustifyContent::Center,
                            align_items: AlignItems::Center,
                            border: UiRect::all(px(1)),
                            border_radius: BorderRadius::all(px(4)),
                            ..default()
                        },
                        BackgroundColor(Color::srgb(0.16, 0.19, 0.27)),
                        BorderColor::all(Color::srgb(0.34, 0.39, 0.5)),
                        children![(
                            Text::new("CLEAR CANVAS"),
                            TextFont { font_size: FontSize::Px(12.0), ..default() },
                            TextColor(Color::WHITE),
                        )],
                    ));
                panel.spawn((
                        Text::new(if collection.cards.is_empty() {
                            "No cards yet. Collect sprites in the main window with Space."
                        } else {
                            "Click a card to add it. Drag to guide it. Scenes autosave with the ROM."
                        }),
                    TextFont { font_size: FontSize::Px(11.0), ..default() },
                    TextColor(Color::srgb(0.74, 0.79, 0.88)),
                    SandboxStatusText,
                ));
                sandbox_library = Some(
                    panel
                        .spawn((
                            Node {
                                width: percent(100),
                                flex_grow: 1.0,
                                flex_basis: px(0),
                                min_height: px(0),
                                flex_direction: FlexDirection::Column,
                                row_gap: px(8),
                                overflow: Overflow::scroll_y(),
                                ..default()
                            },
                            ScrollPosition::default(),
                            SandboxCardLibrary,
                        ))
                        .id(),
                );
            });
        });

    commands
        .spawn((
            Node {
                width: percent(100),
                height: percent(100),
                position_type: PositionType::Relative,
                ..default()
            },
            UiTargetCamera(world_ui_camera),
        ))
        .with_children(|root| {
            root.spawn((
                Text::new("ROM WORLD · LIVE LEVEL + BACKGROUND GRAPHICS"),
                TextFont { font_size: FontSize::Px(16.0), ..default() },
                TextColor(Color::srgb(0.88, 0.92, 1.0)),
                Node {
                    position_type: PositionType::Absolute,
                    left: px(18),
                    top: px(16),
                    ..default()
                },
            ));
            root.spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: px(18),
                    top: px(48),
                    width: px(336),
                    height: px(254),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(5),
                    padding: UiRect::all(px(7)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(5)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.035, 0.047, 0.075, 0.9)),
                BorderColor::all(Color::srgb(0.2, 0.27, 0.38)),
            ))
            .with_children(|frame_panel| {
                frame_panel.spawn((
                    Text::new("LIVE ROM FRAME"),
                    TextFont { font_size: FontSize::Px(11.0), ..default() },
                    TextColor(Color::srgb(0.88, 0.92, 1.0)),
                ));
                frame_panel.spawn((
                    ImageNode {
                        image: screen.image.clone(),
                        image_mode: NodeImageMode::Stretch,
                        ..default()
                    },
                    Node { width: percent(100), flex_grow: 1.0, min_height: px(0), ..default() },
                    BackgroundColor(Color::BLACK),
                ));
            });
            root.spawn((
                Node {
                    width: px(280),
                    height: px(360),
                    position_type: PositionType::Absolute,
                    top: px(18),
                    right: px(18),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(5),
                    padding: UiRect::all(px(8)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(5)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.035, 0.047, 0.075, 0.9)),
                BorderColor::all(Color::srgb(0.2, 0.27, 0.38)),
            ))
            .with_children(|panel| {
                panel.spawn((
                    Text::new("SHARED WORLD MAP"),
                    TextFont { font_size: FontSize::Px(12.0), ..default() },
                    TextColor(Color::srgb(0.74, 0.84, 0.96)),
                ));
                world_map = Some(
                    panel
                        .spawn((
                            Node {
                                width: percent(100),
                                height: px(142),
                                position_type: PositionType::Relative,
                                overflow: Overflow::clip(),
                                border: UiRect::all(px(1)),
                                border_radius: BorderRadius::all(px(4)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.025, 0.035, 0.055)),
                            BorderColor::all(Color::srgb(0.2, 0.27, 0.38)),
                        ))
                        .with_children(|map| {
                            for index in 1..4 {
                                let coordinate = index as f32 * 25.0;
                                map.spawn((
                                    Node {
                                        position_type: PositionType::Absolute,
                                        left: percent(coordinate),
                                        width: px(1),
                                        height: percent(100),
                                        ..default()
                                    },
                                    BackgroundColor(Color::srgb(0.09, 0.12, 0.17)),
                                ));
                                map.spawn((
                                    Node {
                                        position_type: PositionType::Absolute,
                                        top: percent(coordinate),
                                        width: percent(100),
                                        height: px(1),
                                        ..default()
                                    },
                                    BackgroundColor(Color::srgb(0.09, 0.12, 0.17)),
                                ));
                            }
                        })
                        .id(),
                );
                panel.spawn((
                    Text::new("Cards: amber · Camera: blue"),
                    TextFont { font_size: FontSize::Px(10.0), ..default() },
                    TextColor(Color::srgb(0.65, 0.74, 0.86)),
                ));
                panel.spawn((
                    Text::new("LIVE ROM TILE PLANES"),
                    TextFont { font_size: FontSize::Px(11.0), ..default() },
                    TextColor(Color::srgb(0.88, 0.92, 1.0)),
                ));
                panel
                    .spawn(Node {
                        width: percent(100),
                        flex_direction: FlexDirection::Row,
                        column_gap: px(6),
                        min_height: px(0),
                        ..default()
                    })
                    .with_children(|previews| {
                        for (label, image) in [
                            ("LEVEL · PLANE A", rom_world_textures.plane_a.clone()),
                            ("BACKGROUND · PLANE B", rom_world_textures.plane_b.clone()),
                        ] {
                            previews
                                .spawn(Node {
                                    width: percent(50),
                                    flex_direction: FlexDirection::Column,
                                    row_gap: px(4),
                                    min_width: px(0),
                                    ..default()
                                })
                                .with_children(|preview| {
                                    preview.spawn((
                                        Text::new(label),
                                        TextFont { font_size: FontSize::Px(9.0), ..default() },
                                        TextColor(Color::srgb(0.74, 0.84, 0.96)),
                                    ));
                                    preview.spawn((
                                        ImageNode {
                                            image,
                                            image_mode: NodeImageMode::Stretch,
                                            ..default()
                                        },
                                        Node {
                                            width: percent(100),
                                            height: px(120),
                                            border: UiRect::all(px(1)),
                                            ..default()
                                        },
                                        BackgroundColor(Color::srgb(0.025, 0.035, 0.055)),
                                        BorderColor::all(Color::srgb(0.2, 0.27, 0.38)),
                                    ));
                                });
                        }
                    });
            });
        });

    if let (Some(sandbox_map), Some(world_map)) = (sandbox_map, world_map) {
        let map_roots = [sandbox_map, world_map];
        commands.insert_resource(SandboxMapRoot(map_roots));
        for map_root in map_roots {
            commands.entity(map_root).with_children(|map| {
                map.spawn((
                    Node {
                        position_type: PositionType::Absolute,
                        width: px(10),
                        height: px(10),
                        left: percent(50),
                        top: percent(0),
                        border_radius: BorderRadius::all(px(2)),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.35, 0.82, 1.0)),
                    SandboxMapMarker(SandboxMapMarkerKind::Camera),
                ));
                for (placement_index, placement) in sandbox_layout.placements.iter().enumerate() {
                    if (placement.card_index as usize) < collection.cards.len() {
                        let map_position =
                            sandbox_map_position(Vec3::new(placement.x, placement.y, placement.z));
                        map.spawn((
                            Node {
                                position_type: PositionType::Absolute,
                                width: px(6),
                                height: px(6),
                                left: percent(map_position.x),
                                top: percent(map_position.y),
                                border_radius: BorderRadius::all(px(3)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.95, 0.72, 0.35)),
                            SandboxMapMarker(SandboxMapMarkerKind::Card(placement_index)),
                        ));
                    }
                }
            });
        }
    }

    let mut gallery_entity = None;
    commands
        .spawn((
            Node {
                width: percent(100),
                height: percent(100),
                flex_direction: FlexDirection::Row,
                ..default()
            },
            BackgroundColor(Color::srgb(0.035, 0.047, 0.075)),
        ))
        .with_children(|root| {
            root.spawn((
                Node {
                    width: percent(70),
                    height: percent(100),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    padding: UiRect::all(px(24)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.06, 0.075, 0.11)),
            ));

            root.spawn((
                Node {
                    width: percent(30),
                    height: percent(100),
                    flex_direction: FlexDirection::Column,
                    row_gap: px(16),
                    padding: UiRect::all(px(24)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.09, 0.11, 0.16)),
            ))
            .with_children(|panel| {
                panel.spawn((
                    Text::new("JGENESIS CARD HUNT"),
                    TextFont { font_size: FontSize::Px(26.0), ..default() },
                    TextColor(Color::srgb(0.98, 0.76, 0.33)),
                ));
                panel.spawn((
                    Text::new("Score: 0"),
                    TextFont { font_size: FontSize::Px(22.0), ..default() },
                    TextColor(Color::WHITE),
                    ScoreText,
                ));
                panel.spawn((
                    Text::new(
                        "Press SPACE to collect a visible sprite.\nArrow keys + Z/X/C/A/S/D play.\nClick a card to cycle its tag or reset to AUTO.",
                    ),
                    TextFont { font_size: FontSize::Px(16.0), ..default() },
                    TextColor(Color::srgb(0.74, 0.79, 0.88)),
                ));
                panel.spawn((
                    Text::new("Run a Genesis ROM to discover cards."),
                    TextFont { font_size: FontSize::Px(15.0), ..default() },
                    TextColor(Color::srgb(0.95, 0.83, 0.55)),
                    StatusText,
                ));
                panel.spawn((
                    Text::new("COLLECTION"),
                    TextFont { font_size: FontSize::Px(18.0), ..default() },
                    TextColor(Color::WHITE),
                ));
                gallery_entity = Some(
                    panel
                        .spawn((
                            Node {
                                width: percent(100),
                                flex_grow: 1.0,
                                flex_basis: px(0),
                                flex_direction: FlexDirection::Row,
                                flex_wrap: FlexWrap::Wrap,
                                column_gap: px(10),
                                row_gap: px(10),
                                min_height: px(0),
                                overflow: Overflow::scroll_y(),
                                ..default()
                            },
                            ScrollPosition::default(),
                            CardGallery,
                        ))
                        .id(),
                );
            });

            root.spawn((
                ImageNode {
                    image: screen.image.clone(),
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Node {
                    position_type: PositionType::Absolute,
                    width: px(1),
                    height: px(1),
                    ..default()
                },
                GameDisplay,
            ));
        });

    let card_assets: Vec<_> = collection
        .cards
        .iter()
        .map(|card| {
            let mut image = image_from_pixels(
                FrameSize { width: card.width, height: card.height },
                &card.artwork,
            );
            image.sampler = ImageSampler::nearest();
            let image = images.add(image);
            let material = materials.add(sandbox_image_material(image.clone()));
            (image, material)
        })
        .collect();

    for (index, (card, (image, material))) in collection.cards.iter().zip(&card_assets).enumerate()
    {
        if let Some(gallery) = gallery_entity {
            spawn_card_widget(&mut commands, gallery, image.clone(), index, card);
        }
        if let Some(library) = sandbox_library {
            spawn_sandbox_library_card(
                &mut commands,
                library,
                image.clone(),
                material.clone(),
                index,
                card,
            );
        }
    }

    if sandbox_canvas.is_some() {
        for (placement_index, placement) in sandbox_layout.placements.iter().enumerate() {
            let card_index = placement.card_index as usize;
            if let (Some(card), Some((_, material))) =
                (collection.cards.get(card_index), card_assets.get(card_index))
            {
                spawn_sandbox_object(
                    &mut commands,
                    &sandbox_assets,
                    material.clone(),
                    card,
                    placement_index,
                    placement,
                    Quat::IDENTITY,
                );
            }
        }
    }
}

fn spawn_sandbox_library_card(
    commands: &mut Commands<'_, '_>,
    library: Entity,
    image: Handle<Image>,
    material: Handle<StandardMaterial>,
    card_index: usize,
    card: &SpriteCard,
) {
    let classification = card.classification();
    commands.entity(library).with_children(|parent| {
        parent.spawn((
            Button,
            Hovered::default(),
            SandboxLibraryCard { card_index, material },
            observe(spawn_sandbox_card),
            Node {
                width: percent(100),
                min_height: px(62),
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(10),
                padding: UiRect::all(px(6)),
                border: UiRect::all(px(2)),
                border_radius: BorderRadius::all(px(4)),
                ..default()
            },
            BackgroundColor(Color::srgb(0.16, 0.19, 0.27)),
            BorderColor::all(classification.border_color()),
            children![
                (
                    ImageNode { image, image_mode: NodeImageMode::Stretch, ..default() },
                    Node { width: px(46), height: px(46), ..default() },
                ),
                (
                    Node { flex_direction: FlexDirection::Column, row_gap: px(3), ..default() },
                    children![
                        (
                            Text::new(format!("CARD {:03}", card_index + 1)),
                            TextFont { font_size: FontSize::Px(12.0), ..default() },
                            TextColor(Color::WHITE),
                        ),
                        (
                            Text::new(card.classification_label()),
                            TextFont { font_size: FontSize::Px(10.0), ..default() },
                            TextColor(classification.border_color()),
                            CardClassificationLabel { card_index },
                        ),
                    ],
                ),
            ],
        ));
    });
}

fn spawn_sandbox_object(
    commands: &mut Commands<'_, '_>,
    assets: &SandboxRenderAssets,
    image_material: Handle<StandardMaterial>,
    card: &SpriteCard,
    placement_index: usize,
    placement: &SandboxPlacement,
    billboard_rotation: Quat,
) {
    let border_material = assets.border_material(card.classification());
    commands
        .spawn((
            SandboxObject { placement_index },
            Transform::from_translation(Vec3::new(placement.x, placement.y, placement.z))
                .with_rotation(billboard_rotation),
            Visibility::Visible,
        ))
        .with_children(|card| {
            card.spawn((
                SandboxCardBorder { card_index: placement.card_index as usize },
                Mesh3d(assets.card_border_mesh.clone()),
                MeshMaterial3d(border_material.clone()),
            ));
            card.spawn((
                Mesh3d(assets.card_background_mesh.clone()),
                MeshMaterial3d(assets.card_background_material.clone()),
                Transform::from_xyz(0.0, 0.0, 1.0),
            ));
            card.spawn((
                Mesh3d(assets.card_art_mesh.clone()),
                MeshMaterial3d(image_material),
                Transform::from_xyz(0.0, 7.0, 2.0),
            ));
            card.spawn((
                SandboxCardBorder { card_index: placement.card_index as usize },
                Mesh3d(assets.card_badge_mesh.clone()),
                MeshMaterial3d(border_material),
                Transform::from_xyz(0.0, -42.0, 2.0),
            ));
        });
}

fn spawn_sandbox_card(
    activate: On<'_, '_, Activate>,
    mut commands: Commands<'_, '_>,
    library_cards: Query<'_, '_, &SandboxLibraryCard>,
    collection: Res<'_, CardCollection>,
    render_assets: Res<'_, SandboxRenderAssets>,
    map_root: Res<'_, SandboxMapRoot>,
    mut layout: ResMut<'_, SandboxLayout>,
    mut dirty: ResMut<'_, SandboxDirty>,
    mut status: Query<'_, '_, &mut Text, With<SandboxStatusText>>,
) {
    let Ok(library_card) = library_cards.get(activate.event_target()) else {
        return;
    };
    let Some(card) = collection.cards.get(library_card.card_index) else {
        log::error!("Sandbox library references missing card {}", library_card.card_index);
        return;
    };
    if layout.placements.len() >= MAX_SANDBOX_OBJECTS {
        if let Ok(mut text) = status.single_mut() {
            **text = format!("Canvas limit reached ({MAX_SANDBOX_OBJECTS}). Clear it to add more.");
        }
        return;
    }
    let Ok(card_index) = u32::try_from(library_card.card_index) else {
        log::error!("Card index {} cannot be saved in sandbox layout", library_card.card_index);
        return;
    };

    let placement_index = layout.placements.len();
    let column = placement_index % 7;
    let row = (placement_index / 7) % 5;
    let angle = placement_index as f32 * 2.399_963_1;
    let speed = match card.classification() {
        CardKind::Number => 62.0,
        CardKind::Text => 24.0,
        CardKind::Artwork => 38.0,
    };
    let placement = SandboxPlacement {
        card_index,
        x: SANDBOX_MIN_X
            + SANDBOX_CARD_WIDTH * 0.5
            + column as f32 * (SANDBOX_MAX_X - SANDBOX_MIN_X - SANDBOX_CARD_WIDTH) / 6.0,
        y: SANDBOX_MAX_Y - SANDBOX_CARD_HEIGHT * 0.5 - row as f32 * 100.0,
        z: SANDBOX_MIN_Z + 40.0 + (placement_index % 6) as f32 * 40.0,
        velocity_x: angle.cos() * speed,
        velocity_y: angle.sin() * speed,
        velocity_z: (angle * 0.7).cos() * 18.0,
    };
    layout.placements.push(placement);
    dirty.0 = true;
    if let Ok(mut text) = status.single_mut() {
        **text = format!("Added CARD {:03} to the canvas.", library_card.card_index + 1);
    }
    spawn_sandbox_object(
        &mut commands,
        &render_assets,
        library_card.material.clone(),
        card,
        placement_index,
        &placement,
        Quat::IDENTITY,
    );
    let map_position = sandbox_map_position(Vec3::new(placement.x, placement.y, placement.z));
    for map_root in map_root.0 {
        commands.entity(map_root).with_children(|map| {
            map.spawn((
                Node {
                    position_type: PositionType::Absolute,
                    width: px(6),
                    height: px(6),
                    left: percent(map_position.x),
                    top: percent(map_position.y),
                    border_radius: BorderRadius::all(px(3)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.95, 0.72, 0.35)),
                SandboxMapMarker(SandboxMapMarkerKind::Card(placement_index)),
            ));
        });
    }
}

fn clear_sandbox(
    _: On<'_, '_, Activate>,
    mut commands: Commands<'_, '_>,
    objects: Query<'_, '_, Entity, With<SandboxObject>>,
    map_markers: Query<'_, '_, (Entity, &SandboxMapMarker)>,
    mut layout: ResMut<'_, SandboxLayout>,
    mut dirty: ResMut<'_, SandboxDirty>,
    mut status: Query<'_, '_, &mut Text, With<SandboxStatusText>>,
) {
    for entity in &objects {
        commands.entity(entity).despawn();
    }
    for (entity, marker) in &map_markers {
        if matches!(marker.0, SandboxMapMarkerKind::Card(_)) {
            commands.entity(entity).despawn();
        }
    }
    layout.placements.clear();
    dirty.0 = true;
    if let Ok(mut text) = status.single_mut() {
        **text = "Canvas cleared.".to_owned();
    }
}

fn scroll_sandbox_library(
    mut mouse_wheel: MessageReader<'_, '_, MouseWheel>,
    windows: Query<'_, '_, (Entity, &Window), With<SandboxWindow>>,
    mut library: Query<
        '_,
        '_,
        (&mut ScrollPosition, &ComputedNode, &UiGlobalTransform),
        With<SandboxCardLibrary>,
    >,
) {
    let Ok((window_entity, window)) = windows.single() else {
        return;
    };
    let events: Vec<_> =
        mouse_wheel.read().filter(|event| event.window == window_entity).copied().collect();
    if events.is_empty() {
        return;
    }
    let Some(cursor_position) = window.physical_cursor_position() else {
        return;
    };
    let Ok((mut scroll_position, computed, transform)) = library.single_mut() else {
        return;
    };
    scroll_viewport(&events, &mut scroll_position, computed, transform, cursor_position);
}

fn resize_sandbox_camera_viewport(
    windows: Query<'_, '_, &Window, With<SandboxWindow>>,
    mut cameras: Query<'_, '_, &mut Camera, With<SandboxCamera>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let Ok(mut camera) = cameras.single_mut() else {
        return;
    };
    camera.viewport = Some(Viewport {
        physical_position: UVec2::ZERO,
        physical_size: UVec2::new(
            ((window.physical_width() as f32 * 0.76).round() as u32).max(1),
            window.physical_height().max(1),
        ),
        depth: 0.0..1.0,
    });
}

fn update_sandbox(
    time: Res<'_, Time>,
    keyboard: Res<'_, ButtonInput<KeyCode>>,
    mouse_buttons: Res<'_, ButtonInput<MouseButton>>,
    mut mouse_motion: MessageReader<'_, '_, MouseMotion>,
    windows: Query<'_, '_, &Window, With<SandboxWindow>>,
    mut cameras: Query<
        '_,
        '_,
        (&Camera, &mut Transform),
        (With<SandboxCamera>, Without<SandboxObject>),
    >,
    collection: Res<'_, CardCollection>,
    mut layout: ResMut<'_, SandboxLayout>,
    mut dirty: ResMut<'_, SandboxDirty>,
    mut objects: Query<'_, '_, (Entity, &SandboxObject, &mut Transform)>,
    mut map_markers: Query<'_, '_, (&SandboxMapMarker, &mut Node)>,
    mut drag: Local<'_, Option<SandboxDrag>>,
    mut fly: Local<'_, SandboxFlyState>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let Ok((camera, mut camera_transform)) = cameras.single_mut() else {
        return;
    };
    let mouse_delta = mouse_motion.read().fold(Vec2::ZERO, |sum, event| sum + event.delta);
    let cursor = window.cursor_position().filter(|position| position.x < window.width() * 0.76);
    if window.focused && mouse_buttons.pressed(MouseButton::Right) && cursor.is_some() {
        fly.yaw = (fly.yaw - mouse_delta.x * 0.003).rem_euclid(std::f32::consts::TAU);
        fly.pitch = (fly.pitch - mouse_delta.y * 0.003).clamp(-1.45, 1.45);
        camera_transform.rotation =
            Quat::from_rotation_y(fly.yaw) * Quat::from_rotation_x(fly.pitch);
    }
    if window.focused {
        let mut movement = Vec3::ZERO;
        let forward = camera_transform.rotation * Vec3::NEG_Z;
        let right = camera_transform.rotation * Vec3::X;
        if keyboard.pressed(KeyCode::KeyW) {
            movement += forward;
        }
        if keyboard.pressed(KeyCode::KeyS) {
            movement -= forward;
        }
        if keyboard.pressed(KeyCode::KeyD) {
            movement += right;
        }
        if keyboard.pressed(KeyCode::KeyA) {
            movement -= right;
        }
        if keyboard.pressed(KeyCode::KeyE) {
            movement += Vec3::Y;
        }
        if keyboard.pressed(KeyCode::KeyQ) {
            movement -= Vec3::Y;
        }
        if movement != Vec3::ZERO {
            let boost =
                keyboard.pressed(KeyCode::ShiftLeft) || keyboard.pressed(KeyCode::ShiftRight);
            let speed = if boost { 900.0 } else { 320.0 };
            camera_transform.translation +=
                movement.normalize() * speed * time.delta_secs().min(1.0 / 30.0);
        }
    }

    let camera_transform = GlobalTransform::from(*camera_transform);
    let rotation = camera_transform.rotation();
    let normal = rotation * Vec3::Z;
    let ray =
        cursor.and_then(|position| camera.viewport_to_world(&camera_transform, position).ok());

    if mouse_buttons.just_pressed(MouseButton::Left) {
        *drag = None;
        if let Some(ray) = ray {
            let mut closest = None;
            for (entity, object, transform) in &mut objects {
                let Some((hit, distance)) =
                    intersect_sandbox_plane(&ray, transform.translation, normal)
                else {
                    continue;
                };
                let card_local = transform.rotation.inverse() * (hit - transform.translation);
                if card_local.x.abs() > SANDBOX_CARD_WIDTH * 0.5
                    || card_local.y.abs() > SANDBOX_CARD_HEIGHT * 0.5
                {
                    continue;
                }
                if closest.is_none_or(|(_, _, _, closest_distance)| distance < closest_distance) {
                    closest = Some((entity, object.placement_index, hit, distance));
                }
            }
            if let Some((entity, placement_index, hit, _)) = closest {
                let Some(placement) = layout.placements.get(placement_index) else {
                    return;
                };
                let card_position = Vec3::new(placement.x, placement.y, placement.z);
                *drag = Some(SandboxDrag {
                    entity,
                    placement_index,
                    pointer_offset: card_position - hit,
                    plane_origin: card_position,
                });
            }
        }
    }

    if (mouse_buttons.pressed(MouseButton::Left) || mouse_buttons.just_released(MouseButton::Left))
        && let (Some(drag_state), Some(ray)) = (*drag, ray)
        && let Some((hit, _)) = intersect_sandbox_plane(&ray, drag_state.plane_origin, normal)
    {
        let mut position = hit + drag_state.pointer_offset;
        clamp_sandbox_position(&mut position);
        if let Some(placement) = layout.placements.get_mut(drag_state.placement_index) {
            placement.x = position.x;
            placement.y = position.y;
            placement.z = position.z;
            dirty.0 = true;
        }
    }

    if mouse_buttons.just_released(MouseButton::Left) {
        *drag = None;
    }

    let dragged_placement = drag.map(|state| state.placement_index);
    if advance_sandbox(
        &mut layout,
        &collection,
        time.delta_secs().min(1.0 / 30.0),
        dragged_placement,
    ) {
        dirty.0 = true;
    }

    for (entity, object, mut transform) in &mut objects {
        if let Some(placement) = layout.placements.get(object.placement_index) {
            transform.translation = Vec3::new(placement.x, placement.y, placement.z);
            transform.rotation = rotation;
        }
        if Some(entity) == drag.map(|state| state.entity) {
            transform.rotation = rotation;
        }
    }

    for (marker, mut node) in &mut map_markers {
        let position = match marker.0 {
            SandboxMapMarkerKind::Camera => camera_transform.translation(),
            SandboxMapMarkerKind::Card(placement_index) => {
                let Some(placement) = layout.placements.get(placement_index) else {
                    continue;
                };
                Vec3::new(placement.x, placement.y, placement.z)
            }
        };
        let map_position = sandbox_map_position(position);
        node.left = percent(map_position.x);
        node.top = percent(map_position.y);
    }
}

fn sync_sandbox_world_camera(
    source: Query<'_, '_, &Transform, (With<SandboxCamera>, Without<SandboxWorldCamera>)>,
    mut target: Query<'_, '_, &mut Transform, (With<SandboxWorldCamera>, Without<SandboxCamera>)>,
) {
    if let (Ok(source), Ok(mut target)) = (source.single(), target.single_mut()) {
        *target = *source;
    }
}

fn intersect_sandbox_plane(ray: &Ray3d, origin: Vec3, normal: Vec3) -> Option<(Vec3, f32)> {
    let direction = *ray.direction;
    let denominator = direction.dot(normal);
    if denominator.abs() <= f32::EPSILON {
        return None;
    }
    let distance = (origin - ray.origin).dot(normal) / denominator;
    (distance > 0.0).then(|| (ray.get_point(distance), distance))
}

fn clamp_sandbox_position(position: &mut Vec3) {
    position.x = position
        .x
        .clamp(SANDBOX_MIN_X + SANDBOX_CARD_WIDTH * 0.5, SANDBOX_MAX_X - SANDBOX_CARD_WIDTH * 0.5);
    position.y = position.y.clamp(
        SANDBOX_MIN_Y + SANDBOX_CARD_HEIGHT * 0.5,
        SANDBOX_MAX_Y - SANDBOX_CARD_HEIGHT * 0.5,
    );
    position.z = position.z.clamp(SANDBOX_MIN_Z, SANDBOX_MAX_Z);
}

fn advance_sandbox(
    layout: &mut SandboxLayout,
    collection: &CardCollection,
    delta: f32,
    dragged_placement: Option<usize>,
) -> bool {
    if delta <= 0.0 || layout.placements.is_empty() {
        return false;
    }

    let classifications: Vec<_> = layout
        .placements
        .iter()
        .map(|placement| {
            collection
                .cards
                .get(placement.card_index as usize)
                .map(SpriteCard::classification)
                .unwrap_or(CardKind::Artwork)
        })
        .collect();
    let mut positions: Vec<_> = layout
        .placements
        .iter()
        .map(|placement| Vec3::new(placement.x, placement.y, placement.z))
        .collect();

    for index in 0..layout.placements.len() {
        if Some(index) == dragged_placement {
            continue;
        }
        let classification = classifications[index];
        let mut acceleration = Vec3::ZERO;
        match classification {
            CardKind::Text => {
                let nearest_number = classifications
                    .iter()
                    .enumerate()
                    .filter(|(other_index, other_kind)| {
                        *other_index != index && **other_kind == CardKind::Number
                    })
                    .min_by(|(left_index, _), (right_index, _)| {
                        let position = positions[index];
                        let left_distance = positions[*left_index].distance_squared(position);
                        let right_distance = positions[*right_index].distance_squared(position);
                        left_distance.total_cmp(&right_distance)
                    });
                if let Some((number_index, _)) = nearest_number {
                    let direction = positions[number_index] - positions[index];
                    acceleration += direction.normalize_or_zero() * 36.0;
                }
            }
            CardKind::Artwork => {
                for (other_index, other_position) in positions.iter().enumerate() {
                    if other_index == index {
                        continue;
                    }
                    let away = positions[index] - *other_position;
                    let distance = away.length();
                    if distance > 0.0 && distance < 180.0 {
                        acceleration += away / distance * (180.0 - distance) * 0.65;
                    }
                }
            }
            CardKind::Number => {}
        }

        let placement = layout.placements[index];
        let mut velocity =
            Vec3::new(placement.velocity_x, placement.velocity_y, placement.velocity_z);
        velocity += acceleration * delta;
        let max_speed = match classification {
            CardKind::Number => 76.0,
            CardKind::Text => 44.0,
            CardKind::Artwork => 42.0,
        };
        if velocity.length() > max_speed {
            velocity = velocity.normalize() * max_speed;
        }
        positions[index] += velocity * delta;
        layout.placements[index].velocity_x = velocity.x;
        layout.placements[index].velocity_y = velocity.y;
        layout.placements[index].velocity_z = velocity.z;
    }

    let min_position = Vec3::new(SANDBOX_MIN_X + 38.0, SANDBOX_MIN_Y + 50.0, SANDBOX_MIN_Z);
    let max_position = Vec3::new(SANDBOX_MAX_X - 38.0, SANDBOX_MAX_Y - 50.0, SANDBOX_MAX_Z);
    for (index, (placement, position)) in
        layout.placements.iter_mut().zip(&mut positions).enumerate()
    {
        if Some(index) == dragged_placement {
            continue;
        }
        bounce_axis(&mut position.x, &mut placement.velocity_x, min_position.x, max_position.x);
        bounce_axis(&mut position.y, &mut placement.velocity_y, min_position.y, max_position.y);
        bounce_axis(&mut position.z, &mut placement.velocity_z, min_position.z, max_position.z);
    }

    for first in 0..positions.len() {
        for second in first + 1..positions.len() {
            if Some(first) == dragged_placement || Some(second) == dragged_placement {
                continue;
            }
            let difference = positions[second] - positions[first];
            let distance = difference.length();
            if distance >= 70.0 {
                continue;
            }
            let normal = difference.normalize_or_zero();
            if normal == Vec3::ZERO {
                continue;
            }
            let overlap = (70.0 - distance) * 0.5;
            positions[first] -= normal * overlap;
            positions[second] += normal * overlap;

            let first_velocity = Vec3::new(
                layout.placements[first].velocity_x,
                layout.placements[first].velocity_y,
                layout.placements[first].velocity_z,
            );
            let second_velocity = Vec3::new(
                layout.placements[second].velocity_x,
                layout.placements[second].velocity_y,
                layout.placements[second].velocity_z,
            );
            let relative_speed = (second_velocity - first_velocity).dot(normal);
            if relative_speed < 0.0 {
                let impulse = normal * relative_speed;
                layout.placements[first].velocity_x += impulse.x;
                layout.placements[first].velocity_y += impulse.y;
                layout.placements[first].velocity_z += impulse.z;
                layout.placements[second].velocity_x -= impulse.x;
                layout.placements[second].velocity_y -= impulse.y;
                layout.placements[second].velocity_z -= impulse.z;
            }
        }
    }

    let mut changed = false;
    for (index, (placement, mut position)) in
        layout.placements.iter_mut().zip(positions).enumerate()
    {
        if Some(index) == dragged_placement {
            continue;
        }
        clamp_sandbox_position(&mut position);
        changed |=
            placement.x != position.x || placement.y != position.y || placement.z != position.z;
        placement.x = position.x;
        placement.y = position.y;
        placement.z = position.z;
    }
    changed
}

fn bounce_axis(position: &mut f32, velocity: &mut f32, minimum: f32, maximum: f32) {
    if *position <= minimum {
        *position = minimum;
        *velocity = velocity.abs();
    } else if *position >= maximum {
        *position = maximum;
        *velocity = -velocity.abs();
    }
}

fn persist_sandbox_layout(
    time: Res<'_, Time>,
    path: Res<'_, SandboxScenePath>,
    layout: Res<'_, SandboxLayout>,
    mut dirty: ResMut<'_, SandboxDirty>,
    mut timer: Local<'_, Option<Timer>>,
) {
    if !dirty.0 {
        return;
    }
    let timer = timer.get_or_insert_with(|| Timer::from_seconds(1.0, TimerMode::Repeating));
    if !timer.tick(time.delta()).just_finished() {
        return;
    }
    match encode_sandbox_layout(&layout).and_then(|bytes| fs::write(&path.0, bytes)) {
        Ok(()) => dirty.0 = false,
        Err(error) => log::error!("Failed to save card creator sandbox: {error}"),
    }
}

fn scroll_card_gallery(
    mut mouse_wheel: MessageReader<'_, '_, MouseWheel>,
    windows: Query<'_, '_, (Entity, &Window), With<PrimaryWindow>>,
    mut gallery: Query<
        '_,
        '_,
        (&mut ScrollPosition, &ComputedNode, &UiGlobalTransform),
        With<CardGallery>,
    >,
) {
    let Ok((window_entity, window)) = windows.single() else {
        return;
    };
    let events: Vec<_> =
        mouse_wheel.read().filter(|event| event.window == window_entity).copied().collect();
    if events.is_empty() {
        return;
    }

    let Some(cursor_position) = window.physical_cursor_position() else {
        return;
    };
    let Ok((mut scroll_position, computed, transform)) = gallery.single_mut() else {
        return;
    };
    scroll_viewport(&events, &mut scroll_position, computed, transform, cursor_position);
}

fn scroll_emulator_debug_window(
    mut mouse_wheel: MessageReader<'_, '_, MouseWheel>,
    windows: Query<'_, '_, (Entity, &Window), With<EmulatorDebugWindow>>,
    mut viewport: Query<
        '_,
        '_,
        (&mut ScrollPosition, &ComputedNode, &UiGlobalTransform),
        With<EmulatorDebugViewport>,
    >,
) {
    let Ok((window_entity, window)) = windows.single() else {
        return;
    };
    let events: Vec<_> =
        mouse_wheel.read().filter(|event| event.window == window_entity).copied().collect();
    if events.is_empty() {
        return;
    }

    let Some(cursor_position) = window.physical_cursor_position() else {
        return;
    };
    let Ok((mut scroll_position, computed, transform)) = viewport.single_mut() else {
        return;
    };
    scroll_viewport(&events, &mut scroll_position, computed, transform, cursor_position);
}

fn scroll_viewport(
    events: &[MouseWheel],
    scroll_position: &mut ScrollPosition,
    computed: &ComputedNode,
    transform: &UiGlobalTransform,
    cursor_position: Vec2,
) {
    if !computed.contains_point(*transform, cursor_position) {
        return;
    }

    let max_offset = (computed.content_size() - computed.size()).max(Vec2::ZERO)
        * computed.inverse_scale_factor();
    for event in events {
        let line_scale = if event.unit == MouseScrollUnit::Line { 21.0 } else { 1.0 };
        scroll_position.y = (scroll_position.y - event.y * line_scale).clamp(0.0, max_offset.y);
    }
}

fn scroll_to_bottom_after_collect(
    mut commands: Commands<'_, '_>,
    mut gallery: Query<'_, '_, (Entity, &mut ScrollPosition, &ComputedNode), With<ScrollToBottom>>,
) {
    for (entity, mut scroll_position, computed) in &mut gallery {
        scroll_position.y = (computed.content_size().y - computed.size().y).max(0.0)
            * computed.inverse_scale_factor();
        commands.entity(entity).remove::<ScrollToBottom>();
    }
}

fn update_game(
    keyboard: Res<'_, ButtonInput<KeyCode>>,
    mut runtime: NonSendMut<'_, EmulatorRuntime>,
    mut collection: ResMut<'_, CardCollection>,
    mut screen: ResMut<'_, ScreenTexture>,
    mut images: ResMut<'_, Assets<Image>>,
    mut materials: ResMut<'_, Assets<StandardMaterial>>,
    mut score_text: Query<
        '_,
        '_,
        &mut Text,
        (With<ScoreText>, Without<StatusText>, Without<EmulatorDebugText>),
    >,
    mut status_text: Query<
        '_,
        '_,
        &mut Text,
        (With<StatusText>, Without<ScoreText>, Without<EmulatorDebugText>),
    >,
    mut debug_text: Query<
        '_,
        '_,
        &mut Text,
        (With<EmulatorDebugText>, Without<ScoreText>, Without<StatusText>),
    >,
    gallery: Query<'_, '_, Entity, With<CardGallery>>,
    sandbox_library: Query<'_, '_, Entity, With<SandboxCardLibrary>>,
    windows: Query<'_, '_, &Window, With<PrimaryWindow>>,
    mut game_display: Query<'_, '_, &mut Node, With<GameDisplay>>,
    mut commands: Commands<'_, '_>,
) {
    let primary_window_focused = windows.single().is_ok_and(|window| window.focused);
    if primary_window_focused {
        update_inputs(&mut runtime.inputs, &keyboard);
    } else {
        runtime.inputs = GenesisInputs::default();
    }

    if runtime.error.is_none() {
        let EmulatorRuntime { emulator, renderer, audio, inputs, save_writer, error } =
            &mut *runtime;
        let inputs = *inputs;
        let mut input_poller = ConstantInputPoller(&inputs);
        loop {
            match emulator.tick(renderer, audio, &mut input_poller, save_writer) {
                Ok(TickEffect::FrameRendered) => break,
                Ok(TickEffect::None) => {}
                Err(tick_error) => {
                    *error = Some(tick_error.to_string());
                    break;
                }
            }
        }
    }

    if let Ok(mut text) = debug_text.single_mut() {
        **text = emulator_debug_summary(&runtime.emulator, runtime.renderer.size);
    }

    if runtime.renderer.updated {
        if let Some(mut image) = images.get_mut(&screen.image) {
            let size = Extent3d {
                width: runtime.renderer.size.width,
                height: runtime.renderer.size.height,
                depth_or_array_layers: 1,
            };
            if image.texture_descriptor.size != size {
                image.resize(size);
            }
            image.data = Some(runtime.renderer.pixels.clone());
        }
        screen.frame_size = runtime.renderer.size;
        runtime.renderer.updated = false;
    }

    if let (Ok(window), Ok(mut display)) = (windows.single(), game_display.single_mut()) {
        size_game_display(&mut display, window, screen.frame_size);
    }

    let message = if let Some(error) = &runtime.error {
        format!("Emulator error: {error}")
    } else if primary_window_focused && keyboard.just_pressed(KeyCode::Space) {
        let EmulatorRuntime { emulator, save_writer, .. } = &mut *runtime;
        match collect_visible_sprite(
            emulator,
            save_writer,
            &mut collection,
            &mut images,
            &mut materials,
            gallery.iter().next(),
            sandbox_library.iter().next(),
            &mut commands,
        ) {
            Ok(message) => message,
            Err(error) => format!("Could not save card collection: {error}"),
        }
    } else {
        "Press SPACE to collect a visible sprite.".to_owned()
    };

    if let Ok(mut text) = score_text.single_mut() {
        **text = format!("Score: {}", collection.cards.len());
    }
    if let Ok(mut text) = status_text.single_mut() {
        **text = message;
    }
}

fn emulator_debug_summary(emulator: &GenesisEmulator, frame_size: FrameSize) -> String {
    let debug_state = emulator.vdp_debug_state();
    let internal = debug_state.internal_state();
    let mut output = format!(
        "VIDEO\nFramebuffer: {} x {}\n\nVDP INTERNAL STATE\nScanline: {}\nPixel: {}\nMCLK on scanline: {}\nInternal H: {}\nExternal H: 0x{:02X}\nV counter: 0x{:02X}\nVBlank: {}\nV interrupt pending: {}\nH interrupt pending: {}\nH interrupt counter: {}\nData port mode: {:?}\nData port address: 0x{:06X}\nDMA active: {}",
        frame_size.width,
        frame_size.height,
        internal.scanline,
        internal.pixel,
        internal.scanline_mclk,
        internal.internal_h,
        internal.external_h,
        internal.v,
        internal.vblank_flag,
        internal.v_interrupt_pending,
        internal.h_interrupt_pending,
        internal.h_interrupt_counter,
        internal.data_port_mode,
        internal.data_port_address,
        internal.dma_active,
    );

    debug_state.dump_registers(|group, fields| {
        output.push_str("\n\n");
        output.push_str(group);
        for (label, value) in fields {
            output.push_str("\n  ");
            output.push_str(label);
            output.push_str(": ");
            output.push_str(value);
        }
    });

    output
}

fn update_inputs(inputs: &mut GenesisInputs, keyboard: &ButtonInput<KeyCode>) {
    for (button, key) in [
        (GenesisButton::Up, KeyCode::ArrowUp),
        (GenesisButton::Down, KeyCode::ArrowDown),
        (GenesisButton::Left, KeyCode::ArrowLeft),
        (GenesisButton::Right, KeyCode::ArrowRight),
        (GenesisButton::A, KeyCode::KeyZ),
        (GenesisButton::B, KeyCode::KeyX),
        (GenesisButton::C, KeyCode::KeyC),
        (GenesisButton::X, KeyCode::KeyA),
        (GenesisButton::Y, KeyCode::KeyS),
        (GenesisButton::Z, KeyCode::KeyD),
        (GenesisButton::Start, KeyCode::Enter),
    ] {
        inputs.p1.set_field(button, keyboard.pressed(key));
    }
}

fn collect_visible_sprite(
    emulator: &GenesisEmulator,
    save_writer: &mut FileSaveWriter,
    collection: &mut CardCollection,
    images: &mut Assets<Image>,
    materials: &mut Assets<StandardMaterial>,
    gallery: Option<Entity>,
    sandbox_library: Option<Entity>,
    commands: &mut Commands<'_, '_>,
) -> Result<String, io::Error> {
    let debug_state = emulator.vdp_debug_state();
    let mut sprites = vec![SpriteAttributeEntry::default(); 80];
    let CopySpriteAttributesResult { sprite_table_len, top_left_x, top_left_y } =
        debug_state.copy_sprite_attributes(&mut sprites);

    let Some(card) = sprites.into_iter().take(sprite_table_len as usize).find_map(|sprite| {
        let visible = sprite.x >= top_left_x
            && sprite.x < top_left_x + 320
            && sprite.y >= top_left_y
            && sprite.y < top_left_y + 240;
        if !visible {
            return None;
        }

        let (size, pixels) = debug_state.sprite_image(sprite);
        if !pixels.iter().any(|pixel| pixel.a != 0) {
            return None;
        }
        let artwork =
            pixels.iter().flat_map(|color| [color.r, color.g, color.b, color.a]).collect();
        let card = SpriteCard {
            tile_number: sprite.tile_number,
            width: size.width,
            height: size.height,
            artwork,
            manual_classification: None,
        };
        (!collection.cards.iter().any(|existing| existing.has_same_artwork(&card))).then_some(card)
    }) else {
        return Ok("No new visible sprite cards right now.".to_owned());
    };

    let mut updated_collection = collection.clone();
    updated_collection.cards.push(card.clone());
    save_writer.persist_card_collection(&updated_collection)?;
    *collection = updated_collection;

    let mut image =
        image_from_pixels(FrameSize { width: card.width, height: card.height }, &card.artwork);
    image.sampler = ImageSampler::nearest();
    let image_handle = images.add(image);
    let image_material = materials.add(sandbox_image_material(image_handle.clone()));
    let card_index = collection.cards.len() - 1;

    if let Some(gallery) = gallery {
        spawn_card_widget(commands, gallery, image_handle.clone(), card_index, &card);
        commands.entity(gallery).insert(ScrollToBottom);
    }
    if let Some(library) = sandbox_library {
        spawn_sandbox_library_card(
            commands,
            library,
            image_handle,
            image_material,
            card_index,
            &card,
        );
    }

    Ok(format!("Collected sprite tile {:03X} (+1 point).", card.tile_number))
}

fn spawn_card_widget(
    commands: &mut Commands<'_, '_>,
    gallery: Entity,
    image: Handle<Image>,
    card_index: usize,
    card: &SpriteCard,
) {
    let card_number = card_index + 1;
    let classification = card.classification();
    let classification_label = card.classification_label();

    commands.entity(gallery).with_children(|parent| {
        parent.spawn((
            Button,
            Hovered::default(),
            CardWidget { card_index },
            observe(cycle_card_classification),
            Node {
                width: px(100),
                height: px(138),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                row_gap: px(4),
                padding: UiRect::all(px(6)),
                border: UiRect::all(px(3)),
                border_radius: BorderRadius::all(px(6)),
                ..default()
            },
            BackgroundColor(Color::srgb(0.16, 0.19, 0.27)),
            BorderColor::all(classification.border_color()),
            children![
                (
                    ImageNode { image, image_mode: NodeImageMode::Stretch, ..default() },
                    Node { width: px(68), height: px(68), ..default() },
                ),
                (
                    Text::new(format!("CARD {card_number:03}")),
                    TextFont { font_size: FontSize::Px(11.0), ..default() },
                    TextColor(Color::WHITE),
                ),
                (
                    Text::new(classification_label),
                    TextFont { font_size: FontSize::Px(9.0), ..default() },
                    TextColor(classification.border_color()),
                    CardClassificationLabel { card_index },
                ),
                (
                    Text::new(format!("TILE {:03X}", card.tile_number)),
                    TextFont { font_size: FontSize::Px(9.0), ..default() },
                    TextColor(Color::srgb(0.79, 0.83, 0.91)),
                ),
            ],
        ));
    });
}

fn cycle_card_classification(
    activate: On<'_, '_, Activate>,
    mut collection: ResMut<'_, CardCollection>,
    runtime: NonSendMut<'_, EmulatorRuntime>,
    render_assets: Res<'_, SandboxRenderAssets>,
    mut card_widgets: Query<'_, '_, (&CardWidget, &mut BorderColor), Without<SandboxLibraryCard>>,
    mut sandbox_library_cards: Query<
        '_,
        '_,
        (&SandboxLibraryCard, &mut BorderColor),
        Without<CardWidget>,
    >,
    mut sandbox_card_borders: Query<
        '_,
        '_,
        (&SandboxCardBorder, &mut MeshMaterial3d<StandardMaterial>),
    >,
    mut category_labels: Query<'_, '_, (&CardClassificationLabel, &mut Text)>,
) {
    let Ok((widget, mut border_color)) = card_widgets.get_mut(activate.event_target()) else {
        return;
    };
    let card_index = widget.card_index;
    let Some(card) = collection.cards.get_mut(card_index) else {
        log::error!("Card widget references missing collection entry {card_index}");
        return;
    };

    let previous_override = card.manual_classification;
    card.cycle_manual_classification();
    if let Err(error) = runtime.save_writer.persist_card_collection(&collection) {
        collection.cards[card_index].manual_classification = previous_override;
        log::error!("Failed to save card classification: {error}");
    }

    let card = &collection.cards[card_index];
    let classification = card.classification();
    *border_color = BorderColor::all(classification.border_color());
    for (library_card, mut border_color) in &mut sandbox_library_cards {
        if library_card.card_index == card_index {
            *border_color = BorderColor::all(classification.border_color());
        }
    }
    for (sandbox_border, mut material) in &mut sandbox_card_borders {
        if sandbox_border.card_index == card_index {
            *material = MeshMaterial3d(render_assets.border_material(classification));
        }
    }
    for (label, mut text) in &mut category_labels {
        if label.card_index == card_index {
            **text = card.classification_label();
        }
    }
}

fn image_from_pixels(size: FrameSize, pixels: &[u8]) -> Image {
    Image::new(
        Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 },
        TextureDimension::D2,
        pixels.to_vec(),
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    )
}

fn size_game_display(node: &mut Node, window: &Window, frame_size: FrameSize) {
    let (left, top, width, height) =
        game_display_bounds(frame_size, window.width(), window.height());
    node.width = px(width);
    node.height = px(height);
    node.left = px(left);
    node.top = px(top);
}

fn game_display_bounds(
    frame_size: FrameSize,
    window_width: f32,
    window_height: f32,
) -> (f32, f32, f32, f32) {
    let panel_width = window_width * 0.7;
    let available_width = (panel_width - 48.0).max(1.0);
    let available_height = (window_height - 48.0).max(1.0);
    let scale = (available_width / frame_size.width as f32)
        .min(available_height / frame_size.height as f32);
    let width = frame_size.width as f32 * scale;
    let height = frame_size.height as f32 * scale;
    ((panel_width - width) / 2.0, (window_height - height) / 2.0, width, height)
}

fn framebuffer_pixels(frame_buffer: &[GenesisColor], frame_size: FrameSize) -> Vec<u8> {
    frame_buffer[..frame_size.len() as usize]
        .iter()
        // VDP alpha is a compositing marker, not transparency in the final game image.
        .flat_map(|color| [color.r, color.g, color.b, 255])
        .collect()
}

fn image_from_genesis_colors(size: FrameSize, colors: &[GenesisColor]) -> Image {
    let pixels = genesis_colors_to_pixels(colors);
    image_from_pixels(size, &pixels)
}

fn update_rom_world_textures(
    time: Res<'_, Time>,
    runtime: NonSend<'_, EmulatorRuntime>,
    textures: Res<'_, RomWorldTextures>,
    mut images: ResMut<'_, Assets<Image>>,
    mut timer: Local<'_, Option<Timer>>,
) {
    let timer = timer.get_or_insert_with(|| Timer::from_seconds(0.25, TimerMode::Repeating));
    if !timer.tick(time.delta()).just_finished() {
        return;
    }

    let vdp = runtime.emulator.vdp_debug_state();
    let (size, colors) = vdp.background_plane_image(BackgroundPlane::PlaneA);
    let pixels = genesis_colors_to_pixels(&colors);
    {
        let Some(mut image) = images.get_mut(&textures.plane_a) else {
            log::error!("ROM world level texture asset is missing");
            return;
        };
        update_image_pixels(&mut image, size, pixels);
    }

    let (size, colors) = vdp.background_plane_image(BackgroundPlane::PlaneB);
    let pixels = genesis_colors_to_pixels(&colors);
    let Some(mut image) = images.get_mut(&textures.plane_b) else {
        log::error!("ROM world background texture asset is missing");
        return;
    };
    update_image_pixels(&mut image, size, pixels);
}

fn genesis_colors_to_pixels(colors: &[GenesisColor]) -> Vec<u8> {
    colors.iter().flat_map(|color| [color.r, color.g, color.b, color.a]).collect()
}

fn update_image_pixels(image: &mut Image, size: FrameSize, pixels: Vec<u8>) {
    let extent = Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 };
    if image.texture_descriptor.size != extent {
        image.resize(extent);
    }
    image.data = Some(pixels);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_collection_roundtrips_and_deduplicates_by_artwork() {
        let card = SpriteCard {
            tile_number: 0x123,
            width: 1,
            height: 1,
            artwork: vec![1, 2, 3, 4],
            manual_classification: Some(CardKind::Number),
        };
        let duplicate = SpriteCard { tile_number: 0x456, ..card.clone() };
        let distinct = SpriteCard { artwork: vec![4, 3, 2, 1], ..card.clone() };
        let collection = CardCollection { cards: vec![card.clone()] };

        assert!(collection.cards[0].has_same_artwork(&duplicate));
        assert!(!collection.cards[0].has_same_artwork(&distinct));

        let encoded = encode_card_collection(&collection).unwrap();
        let decoded = decode_card_collection(&encoded).unwrap();
        assert_eq!(decoded, collection);
    }

    #[test]
    fn legacy_card_collections_load_with_automatic_classification() {
        let legacy = LegacyCardCollection {
            cards: vec![LegacySpriteCard {
                tile_number: 0x123,
                width: 1,
                height: 1,
                artwork: vec![1, 2, 3, 4],
            }],
        };
        let bytes = bincode::encode_to_vec(&legacy, bincode::config::standard()).unwrap();

        let collection = decode_card_collection(&bytes).unwrap();

        assert_eq!(collection.cards.len(), 1);
        assert_eq!(collection.cards[0].manual_classification, None);
    }

    #[test]
    fn pixel_art_detector_distinguishes_text_and_numbers() {
        assert_eq!(detect_card_kind(&pixel_text_card("42")), CardKind::Number);
        assert_eq!(detect_card_kind(&pixel_text_card("A2")), CardKind::Text);
        assert_eq!(detect_card_kind(&pixel_text_card("A")), CardKind::Text);
        assert_eq!(detect_card_kind(&pixel_text_card_5x7("1234", 1)), CardKind::Number);
        assert_eq!(detect_card_kind(&pixel_text_card_5x7("MENU", 2)), CardKind::Text);

        let mut noisy_number = pixel_text_card("42");
        noisy_number.artwork[3] = 0;
        assert_eq!(detect_card_kind(&noisy_number), CardKind::Number);

        let transparent_text = pixel_text_card("42");
        let opaque_text = pixel_text_card_with_opaque_background(&transparent_text);
        assert_eq!(detect_card_kind(&opaque_text), CardKind::Number);

        let solid_sprite = SpriteCard {
            tile_number: 0,
            width: 7,
            height: 7,
            artwork: vec![255; 7 * 7 * 4],
            manual_classification: None,
        };
        assert_eq!(detect_card_kind(&solid_sprite), CardKind::Artwork);
    }

    #[test]
    fn manual_card_classification_can_be_cycled_and_reset() {
        let mut card = pixel_text_card("42");
        assert_eq!(card.classification(), CardKind::Number);

        card.cycle_manual_classification();
        assert_eq!(card.classification(), CardKind::Text);
        card.cycle_manual_classification();
        assert_eq!(card.classification(), CardKind::Number);
        card.cycle_manual_classification();
        assert_eq!(card.classification(), CardKind::Artwork);
        card.cycle_manual_classification();
        assert_eq!(card.classification(), CardKind::Number);
        assert_eq!(card.manual_classification, None);
    }

    #[test]
    fn card_collection_path_is_a_rom_sidecar() {
        let save_writer = FileSaveWriter { rom_path: PathBuf::from("game.cards") };

        assert_eq!(save_writer.card_collection_path(), PathBuf::from("game.cards.cards"));
        assert_eq!(save_writer.sandbox_layout_path(), PathBuf::from("game.cards.sandbox"));
    }

    #[test]
    fn sandbox_layout_roundtrips_and_rejects_non_finite_values() {
        let layout = SandboxLayout {
            placements: vec![SandboxPlacement {
                card_index: 3,
                x: 120.5,
                y: 84.25,
                z: -22.0,
                velocity_x: -12.0,
                velocity_y: 8.0,
                velocity_z: 4.0,
            }],
        };
        let encoded = encode_sandbox_layout(&layout).unwrap();
        assert_eq!(decode_sandbox_layout(&encoded).unwrap(), layout);

        let invalid = SandboxLayout {
            placements: vec![SandboxPlacement { x: f32::NAN, ..layout.placements[0] }],
        };
        let encoded = encode_sandbox_layout(&invalid).unwrap();
        assert_eq!(decode_sandbox_layout(&encoded).unwrap_err().kind(), io::ErrorKind::InvalidData,);
    }

    #[test]
    fn legacy_sandbox_layouts_migrate_to_billboard_world_coordinates() {
        let legacy = LegacySandboxLayout {
            placements: vec![LegacySandboxPlacement {
                card_index: 2,
                x: 12.0,
                y: 72.0,
                velocity_x: 30.0,
                velocity_y: -10.0,
            }],
        };
        let mut encoded = SANDBOX_LAYOUT_MAGIC_V1.to_vec();
        encoded.extend(bincode::encode_to_vec(legacy, bincode::config::standard()).unwrap());

        let layout = decode_sandbox_layout(&encoded).unwrap();
        let placement = layout.placements[0];
        assert_eq!(placement.card_index, 2);
        assert_eq!(placement.x, -368.0);
        assert_eq!(placement.y, 258.0);
        assert_eq!(placement.z, 0.0);
        assert_eq!(placement.velocity_x, 30.0);
        assert_eq!(placement.velocity_y, 10.0);
        assert_eq!(placement.velocity_z, 0.0);
    }

    #[test]
    fn sandbox_text_seeks_numbers_and_number_cards_bounce() {
        let collection =
            CardCollection { cards: vec![pixel_text_card("42"), pixel_text_card("A")] };
        let mut layout = SandboxLayout {
            placements: vec![
                SandboxPlacement {
                    card_index: 0,
                    x: 150.0,
                    y: 0.0,
                    z: 0.0,
                    velocity_x: 0.0,
                    velocity_y: 0.0,
                    velocity_z: 0.0,
                },
                SandboxPlacement {
                    card_index: 1,
                    x: 20.0,
                    y: 0.0,
                    z: 0.0,
                    velocity_x: 0.0,
                    velocity_y: 0.0,
                    velocity_z: 0.0,
                },
            ],
        };

        advance_sandbox(&mut layout, &collection, 0.1, None);
        assert!(layout.placements[1].x > 20.0);

        layout.placements[0] =
            SandboxPlacement { x: SANDBOX_MAX_X - 39.0, velocity_x: 100.0, ..layout.placements[0] };
        advance_sandbox(&mut layout, &collection, 0.1, None);
        assert_eq!(layout.placements[0].x, SANDBOX_MAX_X - SANDBOX_CARD_WIDTH * 0.5);
        assert!(layout.placements[0].velocity_x < 0.0);

        layout.placements[0] =
            SandboxPlacement { z: SANDBOX_MAX_Z - 1.0, velocity_z: 100.0, ..layout.placements[0] };
        advance_sandbox(&mut layout, &collection, 0.1, None);
        assert_eq!(layout.placements[0].z, SANDBOX_MAX_Z);
        assert!(layout.placements[0].velocity_z < 0.0);
    }

    #[test]
    fn sandbox_pointer_rays_intersect_billboard_planes() {
        let ray = Ray3d::new(Vec3::new(25.0, -10.0, 100.0), Dir3::NEG_Z);

        assert_eq!(
            intersect_sandbox_plane(&ray, Vec3::ZERO, Vec3::Z),
            Some((Vec3::new(25.0, -10.0, 0.0), 100.0)),
        );
    }

    #[test]
    fn sandbox_map_projects_world_corners_and_center() {
        assert_eq!(sandbox_map_position(Vec3::new(SANDBOX_MIN_X, 0.0, SANDBOX_MAX_Z)), Vec2::ZERO,);
        assert_eq!(
            sandbox_map_position(Vec3::new(SANDBOX_MAX_X, 0.0, SANDBOX_MIN_Z)),
            Vec2::splat(100.0),
        );
        assert_eq!(sandbox_map_position(Vec3::ZERO), Vec2::splat(50.0));
    }

    #[test]
    fn sandbox_camera_and_drag_systems_initialize_without_query_conflicts() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(ButtonInput::<MouseButton>::default())
            .insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(CardCollection::default())
            .insert_resource(SandboxLayout::default())
            .insert_resource(SandboxDirty::default())
            .add_message::<MouseMotion>();
        app.world_mut().spawn((Window { focused: true, ..default() }, SandboxWindow));
        let source_transform = Transform::from_xyz(12.0, 34.0, 900.0);
        app.world_mut().spawn((Camera::default(), source_transform, SandboxCamera));
        let world_camera = app.world_mut().spawn((Transform::default(), SandboxWorldCamera)).id();
        app.add_systems(
            Update,
            (resize_sandbox_camera_viewport, update_sandbox, sync_sandbox_world_camera).chain(),
        );

        app.update();
        assert_eq!(
            app.world().get::<Transform>(world_camera).unwrap().translation,
            source_transform.translation,
        );
    }

    #[test]
    fn framebuffer_pixels_are_opaque_after_vdp_compositing() {
        let frame = [GenesisColor::rgba(36, 73, 109, 1), GenesisColor::rgba(0, 0, 0, 0)];

        assert_eq!(
            framebuffer_pixels(&frame, FrameSize { width: 2, height: 1 }),
            [36, 73, 109, 255, 0, 0, 0, 255],
        );
    }

    #[test]
    fn game_display_fits_logical_viewport_without_changing_aspect_ratio() {
        let (left, top, width, height) =
            game_display_bounds(FrameSize { width: 320, height: 224 }, 550.0, 360.0);

        assert!(left >= 0.0);
        assert!(top >= 0.0);
        assert!(left + width <= 550.0 * 0.7);
        assert!(top + height <= 360.0);
        assert!((width / height - 320.0 / 224.0).abs() < 0.001);
    }

    fn pixel_text_card(text: &str) -> SpriteCard {
        let glyphs: Vec<_> = text
            .chars()
            .map(|character| {
                PIXEL_FONT_3X5.iter().find(|(glyph, _)| *glyph == character).unwrap().1
            })
            .collect();
        let width = glyphs.len() * 4 - 1;
        let height = 5;
        let mut artwork = vec![0; width * height * 4];
        for (glyph_index, glyph) in glyphs.iter().enumerate() {
            for (y, row) in glyph.iter().enumerate() {
                for (x, pixel) in row.bytes().enumerate() {
                    if pixel == b'1' {
                        let offset = (y * width + glyph_index * 4 + x) * 4;
                        artwork[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
            }
        }

        SpriteCard {
            tile_number: 0,
            width: width as u32,
            height: height as u32,
            artwork,
            manual_classification: None,
        }
    }

    fn pixel_text_card_5x7(text: &str, scale: usize) -> SpriteCard {
        let glyphs: Vec<_> = text
            .chars()
            .map(|character| {
                PIXEL_FONT_5X7.iter().find(|(glyph, _)| *glyph == character).unwrap().1
            })
            .collect();
        let width = (glyphs.len() * 6 - 1) * scale + 4;
        let height = 7 * scale + 2;
        let mut artwork = vec![0; width * height * 4];
        for (glyph_index, glyph) in glyphs.iter().enumerate() {
            for (y, row) in glyph.iter().enumerate() {
                for (x, pixel) in row.bytes().enumerate() {
                    if pixel == b'1' {
                        for scale_y in 0..scale {
                            for scale_x in 0..scale {
                                let image_x = 2 + glyph_index * 6 * scale + x * scale + scale_x;
                                let image_y = 1 + y * scale + scale_y;
                                let offset = (image_y * width + image_x) * 4;
                                artwork[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                            }
                        }
                    }
                }
            }
        }

        SpriteCard {
            tile_number: 0,
            width: width as u32,
            height: height as u32,
            artwork,
            manual_classification: None,
        }
    }

    fn pixel_text_card_with_opaque_background(card: &SpriteCard) -> SpriteCard {
        let width = card.width as usize + 4;
        let height = card.height as usize + 2;
        let mut artwork = vec![0; width * height * 4];
        for pixel in artwork.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[24, 48, 72, 255]);
        }

        for y in 0..card.height as usize {
            for x in 0..card.width as usize {
                let source_offset = (y * card.width as usize + x) * 4;
                if card.artwork[source_offset + 3] == 0 {
                    continue;
                }

                let target_offset = ((y + 1) * width + x + 2) * 4;
                artwork[target_offset..target_offset + 4]
                    .copy_from_slice(&card.artwork[source_offset..source_offset + 4]);
            }
        }

        SpriteCard { width: width as u32, height: height as u32, artwork, ..card.clone() }
    }
}
