use bevy::asset::RenderAssetUsages;
use bevy::image::{Image, ImageSampler};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::text::FontSize;
use bevy::window::PrimaryWindow;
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
use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::Duration;

const AUDIO_BUFFER_LEN: usize = 16;
const AUDIO_QUEUE_TARGET: usize = 2048;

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
struct GameDisplay;

#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct SpriteCard {
    tile_number: u16,
    width: u32,
    height: u32,
    artwork: Vec<u8>,
}

impl SpriteCard {
    fn has_same_artwork(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.artwork == other.artwork
    }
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
        bincode::decode_from_slice(&bytes, bincode::config::standard())
            .map(|(collection, _)| collection)
            .map_err(io::Error::other)
    }

    fn persist_card_collection(&self, collection: &CardCollection) -> Result<(), io::Error> {
        let bytes = bincode::encode_to_vec(collection, bincode::config::standard())
            .map_err(io::Error::other)?;
        fs::write(self.card_collection_path(), bytes)
    }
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
    .add_systems(Update, update_game);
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
                    overflow: Overflow::scroll_y(),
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
                        "Press SPACE to collect a visible sprite.\nArrow keys + Z/X/C/A/S/D play.",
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
                                flex_direction: FlexDirection::Row,
                                flex_wrap: FlexWrap::Wrap,
                                column_gap: px(10),
                                row_gap: px(10),
                                ..default()
                            },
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
        for card in &collection.cards {
            let mut image = image_from_pixels(
                FrameSize { width: card.width, height: card.height },
                &card.artwork,
            );
            image.sampler = ImageSampler::nearest();
            spawn_card_widget(&mut commands, gallery, images.add(image), card.tile_number);
        }
    }
}

fn update_game(
    keyboard: Res<'_, ButtonInput<KeyCode>>,
    mut runtime: NonSendMut<'_, EmulatorRuntime>,
    mut collection: ResMut<'_, CardCollection>,
    mut screen: ResMut<'_, ScreenTexture>,
    mut images: ResMut<'_, Assets<Image>>,
    mut score_text: Query<'_, '_, &mut Text, With<ScoreText>>,
    mut status_text: Query<'_, '_, &mut Text, (With<StatusText>, Without<ScoreText>)>,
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
        spawn_card_widget(commands, gallery, image_handle, card.tile_number);
    }

    Ok(format!("Collected sprite tile {:03X} (+1 point).", card.tile_number))
}

fn spawn_card_widget(
    commands: &mut Commands<'_, '_>,
    gallery: Entity,
    image: Handle<Image>,
    tile_number: u16,
) {
    commands.entity(gallery).with_children(|parent| {
        parent.spawn((
            Node {
                width: px(100),
                height: px(120),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                row_gap: px(6),
                padding: UiRect::all(px(6)),
                ..default()
            },
            BackgroundColor(Color::srgb(0.16, 0.19, 0.27)),
            children![
                (
                    ImageNode { image, image_mode: NodeImageMode::Stretch, ..default() },
                    Node { width: px(76), height: px(76), ..default() },
                ),
                (
                    Text::new(format!("TILE {tile_number:03X}")),
                    TextFont { font_size: FontSize::Px(12.0), ..default() },
                    TextColor(Color::WHITE),
                ),
            ],
        ));
    });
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
        let card =
            SpriteCard { tile_number: 0x123, width: 1, height: 1, artwork: vec![1, 2, 3, 4] };
        let duplicate = SpriteCard { tile_number: 0x456, ..card.clone() };
        let distinct = SpriteCard { artwork: vec![4, 3, 2, 1], ..card.clone() };
        let collection = CardCollection { cards: vec![card.clone()] };

        assert!(collection.cards[0].has_same_artwork(&duplicate));
        assert!(!collection.cards[0].has_same_artwork(&distinct));

        let encoded = bincode::encode_to_vec(&collection, bincode::config::standard()).unwrap();
        let (decoded, _) =
            bincode::decode_from_slice::<CardCollection, _>(&encoded, bincode::config::standard())
                .unwrap();
        assert_eq!(decoded, collection);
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
}
