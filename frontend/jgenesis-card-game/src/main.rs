use bevy::asset::RenderAssetUsages;
use bevy::camera::RenderTarget;
use bevy::image::{Image, ImageSampler};
use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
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

#[derive(Resource, Default, Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct CardCollection {
    cards: Vec<SpriteCard>,
}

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
    .insert_resource(card_collection)
    .add_systems(Startup, setup_ui)
    .add_systems(Update, (update_game, scroll_card_gallery, scroll_emulator_debug_window))
    .add_systems(PostUpdate, scroll_to_bottom_after_collect.after(UiSystems::Layout));
    app.run();

    Ok(())
}

fn setup_ui(
    mut commands: Commands<'_, '_>,
    screen: Res<'_, ScreenTexture>,
    collection: Res<'_, CardCollection>,
    mut images: ResMut<'_, Assets<Image>>,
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

    if let Some(gallery) = gallery_entity {
        for (index, card) in collection.cards.iter().enumerate() {
            let mut image = image_from_pixels(
                FrameSize { width: card.width, height: card.height },
                &card.artwork,
            );
            image.sampler = ImageSampler::nearest();
            spawn_card_widget(&mut commands, gallery, images.add(image), index, card);
        }
    }
}

fn scroll_card_gallery(
    mut mouse_wheel: MessageReader<'_, '_, MouseWheel>,
    windows: Query<'_, '_, &Window, With<PrimaryWindow>>,
    mut gallery: Query<
        '_,
        '_,
        (&mut ScrollPosition, &ComputedNode, &UiGlobalTransform),
        With<CardGallery>,
    >,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let events: Vec<_> = mouse_wheel.read().copied().collect();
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
    windows: Query<'_, '_, &Window, With<PrimaryWindow>>,
    mut game_display: Query<'_, '_, &mut Node, With<GameDisplay>>,
    mut commands: Commands<'_, '_>,
) {
    update_inputs(&mut runtime.inputs, &keyboard);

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
    } else if keyboard.just_pressed(KeyCode::Space) {
        let EmulatorRuntime { emulator, save_writer, .. } = &mut *runtime;
        match collect_visible_sprite(
            emulator,
            save_writer,
            &mut collection,
            &mut images,
            gallery.iter().next(),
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
    gallery: Option<Entity>,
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

    if let Some(gallery) = gallery {
        spawn_card_widget(commands, gallery, image_handle, collection.cards.len() - 1, &card);
        commands.entity(gallery).insert(ScrollToBottom);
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
    mut card_widgets: Query<'_, '_, (&CardWidget, &mut BorderColor)>,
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
    for (label, mut text) in &mut category_labels {
        if label.card_index == card_index {
            **text = card.classification_label();
            break;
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
