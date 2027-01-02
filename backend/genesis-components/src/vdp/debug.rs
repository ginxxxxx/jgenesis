use crate::debug::{CopySpriteAttributesResult, CramEntry, SpriteAttributeEntry};
use crate::vdp;
use crate::vdp::colors::ColorTables;
use crate::vdp::registers::{DebugRegister, Registers, ScrollSize};
use crate::vdp::render::PatternGeneratorRowArgs;
use crate::vdp::{
    CachedSpriteData, ColorModifier, ControlWriteFlag, Cram, DataPortLocation, DataPortMode,
    SpriteData, Vdp, Vram, Vsram, colors, render, sprites,
};
use jgenesis_common::debug::{DebugBytesView, DebugMemoryView, DebugWordsView, Endian};
use jgenesis_common::frontend::{Color, FrameSize};
use jgenesis_common::num::U16Ext;
use std::ops::Range;

// Internal state that is mostly not directly readable by software, but can be useful for debugging
#[derive(Debug, Clone)]
pub struct VdpInternalDebugState {
    pub scanline: u16,
    pub scanline_mclk: u64,
    pub pixel: u16,
    pub active_display_pixels: Range<u16>,
    pub internal_h: u16,
    pub external_h: u8,
    pub v: u8,
    pub vblank_flag: bool,
    pub v_interrupt_pending: bool,
    pub h_interrupt_pending: bool,
    pub h_interrupt_counter: u16,
    pub data_port_mode: DataPortMode,
    pub data_port_location: DataPortLocation,
    pub data_port_address: u32,
    pub write_flag: ControlWriteFlag,
    pub dma_active: bool,
}

#[derive(Debug, Clone)]
pub struct VdpDebugState {
    vram: Box<Vram>,
    cram: Box<Cram>,
    vsram: Box<Vsram>,
    color_tables: ColorTables,
    registers: Registers,
    latched_registers: Registers,
    debug_register: DebugRegister,
    cached_sprite_attributes: Box<[CachedSpriteData]>,
    internal_state: VdpInternalDebugState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundPlane {
    PlaneA,
    PlaneB,
}

impl Vdp {
    #[must_use]
    pub fn to_debug_state(&self) -> VdpDebugState {
        let hv = self.hv_counter_internal(self.state.scanline_mclk_cycles);

        VdpDebugState {
            vram: self.vram.clone().into(),
            cram: self.cram.clone().into(),
            vsram: self.vsram.clone().into(),
            color_tables: self.color_tables.clone(),
            registers: self.registers.clone(),
            latched_registers: self.latched_registers.clone(),
            debug_register: self.debug_register,
            cached_sprite_attributes: self.cached_sprite_attributes.clone(),
            internal_state: VdpInternalDebugState {
                scanline: self.state.scanline,
                scanline_mclk: self.state.scanline_mclk_cycles,
                pixel: self.state.pixel,
                active_display_pixels: self
                    .registers
                    .horizontal_display_size
                    .active_display_h_range(),
                internal_h: hv.internal_h,
                external_h: hv.hv_counter.lsb(),
                v: hv.internal_v,
                vblank_flag: hv.vblank_flag,
                v_interrupt_pending: self.state.v_interrupt_pending,
                h_interrupt_pending: self.state.h_interrupt_pending,
                h_interrupt_counter: self.state.h_interrupt_counter,
                data_port_mode: self.control_port.mode,
                data_port_location: self.control_port.location,
                data_port_address: self.control_port.data_port_address,
                write_flag: self.control_port.write_flag,
                dma_active: self.control_port.dma_active,
            },
        }
    }

    pub fn debug_vram_view(&mut self) -> impl DebugMemoryView {
        DebugBytesView(self.vram.as_mut_slice())
    }

    pub fn debug_cram_view(&mut self) -> impl DebugMemoryView {
        DebugWordsView(self.cram.as_mut_slice(), Endian::Big)
    }

    pub fn debug_vsram_view(&mut self) -> impl DebugMemoryView {
        DebugWordsView(self.vsram.as_mut_slice(), Endian::Big)
    }
}

impl VdpDebugState {
    #[must_use]
    pub fn background_plane_image(&self, plane: BackgroundPlane) -> (FrameSize, Vec<Color>) {
        Self::render_background_plane(
            &self.vram,
            &self.cram,
            &self.color_tables,
            &self.latched_registers,
            plane,
        )
    }

    fn render_background_plane(
        vram: &Vram,
        cram: &Cram,
        color_tables: &ColorTables,
        registers: &Registers,
        plane: BackgroundPlane,
    ) -> (FrameSize, Vec<Color>) {
        let cell_height_shift = registers.interlacing_mode.cell_height_shift();
        let cell_height = 1_u32 << cell_height_shift;
        let width = u32::from(registers.horizontal_scroll_size.to_pixels());
        let height = u32::from(registers.vertical_scroll_size.to_pixels()) * cell_height / 8;
        let width_cells = width / 8;
        let height_cells = height / cell_height;
        let name_table_width = match registers.horizontal_scroll_size {
            ScrollSize::Invalid => 32,
            scroll_size => u16::from(scroll_size),
        };
        let name_table_base_addr = match plane {
            BackgroundPlane::PlaneA => registers.scroll_a_base_nt_addr,
            BackgroundPlane::PlaneB => registers.scroll_b_base_nt_addr,
        };
        let mut pixels = vec![Color::TRANSPARENT; (width * height) as usize];

        for tile_y in 0..height_cells {
            for tile_x in 0..width_cells {
                let name_table_offset =
                    (2 * (tile_y * u32::from(name_table_width) + tile_x)) & 0x1FFF;
                let address = name_table_base_addr.wrapping_add(name_table_offset as u16) as usize;
                let word = u16::from_be_bytes([vram[address], vram[(address + 1) & 0xFFFF]]);
                let palette = ((word >> 13) & 0x03) as u8;
                let vertical_flip = word & 0x1000 != 0;
                let horizontal_flip = word & 0x0800 != 0;
                let pattern_generator = word & 0x07FF;

                for tile_row in 0..cell_height {
                    let colors = render::read_pattern_generator_row(
                        vram,
                        PatternGeneratorRowArgs {
                            vertical_flip,
                            horizontal_flip,
                            pattern_generator,
                            row: tile_row as u16,
                            cell_height_shift,
                        },
                    );

                    for (tile_col, color_id) in colors.into_iter().enumerate() {
                        let color = if color_id == 0 {
                            Color::TRANSPARENT
                        } else {
                            parse_gen_color(
                                colors::resolve(cram, palette, color_id),
                                ColorModifier::None,
                                color_tables,
                            )
                        };
                        let x = tile_x * 8 + tile_col as u32;
                        let y = tile_y * cell_height + tile_row;
                        pixels[(y * width + x) as usize] = color;
                    }
                }
            }
        }

        (FrameSize { width, height }, pixels)
    }

    #[must_use]
    pub fn sprite_image(&self, sprite: SpriteAttributeEntry) -> (FrameSize, Vec<Color>) {
        let cell_height_shift = self.registers.interlacing_mode.cell_height_shift();
        let cell_height = 1_u16 << cell_height_shift;
        let width = u32::from(sprite.h_cells) * 8;
        let height = u32::from(sprite.v_cells) * u32::from(cell_height);
        let mut pixels = vec![Color::TRANSPARENT; (width * height) as usize];

        for y in 0..height {
            let sprite_y = if sprite.v_flip { height - 1 - y } else { y };
            let cell_y = (sprite_y / u32::from(cell_height)) as u16;
            let row = (sprite_y % u32::from(cell_height)) as u16;

            for x in 0..width {
                let sprite_x = if sprite.h_flip { width - 1 - x } else { x };
                let cell_x = (sprite_x / 8) as u16;
                let column = (sprite_x % 8) as usize;
                let pattern_generator =
                    sprite.tile_number.wrapping_add(cell_x * u16::from(sprite.v_cells) + cell_y);
                let colors = render::read_pattern_generator_row(
                    &self.vram,
                    PatternGeneratorRowArgs {
                        vertical_flip: false,
                        horizontal_flip: false,
                        pattern_generator,
                        row,
                        cell_height_shift,
                    },
                );
                let color_id = colors[column];

                let pixel = if color_id == 0 {
                    Color::TRANSPARENT
                } else {
                    parse_gen_color(
                        colors::resolve(&self.cram, sprite.palette, color_id),
                        ColorModifier::None,
                        &self.color_tables,
                    )
                };
                pixels[(y * width + x) as usize] = pixel;
            }
        }

        (FrameSize { width, height }, pixels)
    }

    pub fn copy_cram(&self, out: &mut [CramEntry], modifier: ColorModifier) {
        for (out_entry, &cram_color) in out.iter_mut().zip(self.cram.as_ref()) {
            *out_entry = CramEntry {
                value: cram_color,
                color: parse_gen_color(cram_color, modifier, &self.color_tables),
            };
        }
    }

    pub fn copy_vram(&self, out: &mut [Color], palette: u8, row_len: usize) {
        for pattern in 0..vdp::VRAM_LEN / 32 {
            let base_idx = pattern / row_len * row_len * 64 + (pattern % row_len) * 8;

            for row in 0..8 {
                let colors = render::read_pattern_generator_row(
                    &self.vram,
                    PatternGeneratorRowArgs {
                        vertical_flip: false,
                        horizontal_flip: false,
                        pattern_generator: pattern as u16,
                        row: row as u16,
                        cell_height_shift: 3,
                    },
                );

                for (col, color_id) in colors.into_iter().enumerate() {
                    let out_idx = base_idx + row * row_len * 8 + col;
                    let color = colors::resolve(&self.cram, palette, color_id);
                    out[out_idx] = parse_gen_color(color, ColorModifier::None, &self.color_tables);
                    out[out_idx].a = 255;
                }
            }
        }
    }

    pub fn copy_h_scroll(&self, out: &mut [(u16, u16)]) {
        let h_scroll_table_addr = self.latched_registers.h_scroll_table_base_addr;

        for i in 0..256 {
            let h_scroll_addr = h_scroll_table_addr.wrapping_add(4 * i) as usize;
            let h_scroll_a =
                u16::from_be_bytes([self.vram[h_scroll_addr], self.vram[h_scroll_addr + 1]])
                    & 0x3FF;
            let h_scroll_b =
                u16::from_be_bytes([self.vram[h_scroll_addr + 2], self.vram[h_scroll_addr + 3]])
                    & 0x3FF;
            out[i as usize] = (h_scroll_a, h_scroll_b);
        }
    }

    pub fn dump_registers(&self, mut callback: impl FnMut(&str, &[(&str, &str)])) {
        callback(
            "Register #0",
            &[
                ("Horizontal interrupt enabled", bool_str(self.registers.h_interrupt_enabled)),
                ("HV counter latched", bool_str(self.registers.hv_counter_stopped)),
            ],
        );

        callback(
            "Register #1",
            &[
                ("Display enabled", bool_str(self.registers.display_enabled)),
                ("Vertical interrupt enabled", bool_str(self.registers.v_interrupt_enabled)),
                ("DMA enabled", bool_str(self.registers.dma_enabled)),
                ("Vertical resolution", &self.registers.vertical_display_size.to_string()),
                ("Mode", if self.registers.mode_4 { "4" } else { "5" }),
                ("VRAM size", &self.registers.vram_size.to_string()),
            ],
        );

        callback(
            "Register #2",
            &[(
                "Plane A nametable address",
                &format!("${:04X}", self.registers.scroll_a_base_nt_addr),
            )],
        );

        callback(
            "Register #3",
            &[(
                "Window nametable address",
                &format!("${:04X}", self.registers.window_base_nt_addr),
            )],
        );

        callback(
            "Register #4",
            &[(
                "Plane B nametable address",
                &format!("${:04X}", self.registers.scroll_b_base_nt_addr),
            )],
        );

        callback(
            "Register #5",
            &[(
                "Sprite attribute table address",
                &format!("${:04X}", self.registers.sprite_attribute_table_base_addr),
            )],
        );

        callback(
            "Register #7",
            &[
                ("Backdrop palette", &self.registers.background_palette.to_string()),
                ("Backdrop color index", &self.registers.background_color_id.to_string()),
            ],
        );

        callback(
            "Register #10",
            &[("Horizontal interrupt interval", &self.registers.h_interrupt_interval.to_string())],
        );

        callback(
            "Register #11",
            &[
                ("Vertical scroll mode", &self.registers.vertical_scroll_mode.to_string()),
                ("Horizontal scroll mode", &self.registers.horizontal_scroll_mode.to_string()),
            ],
        );

        callback(
            "Register #12",
            &[
                ("Horizontal resolution", &self.registers.horizontal_display_size.to_string()),
                ("Shadow/highlight enabled", bool_str(self.registers.shadow_highlight_flag)),
                ("Screen mode", &self.registers.interlacing_mode.to_string()),
            ],
        );

        callback(
            "Register #13",
            &[(
                "H scroll table address",
                &format!("${:04X}", self.registers.h_scroll_table_base_addr),
            )],
        );

        callback(
            "Register #15",
            &[(
                "Data port auto-increment",
                &format!("0x{:X}", self.registers.data_port_auto_increment),
            )],
        );

        callback(
            "Register #16",
            &[
                ("Vertical plane size", &self.registers.vertical_scroll_size.to_string()),
                ("Horizontal plane size", &self.registers.horizontal_scroll_size.to_string()),
            ],
        );

        callback(
            "Register #17",
            &[
                ("Window horizontal mode", &self.registers.window_horizontal_mode.to_string()),
                ("Window X", &self.registers.window_x_position.to_string()),
            ],
        );

        callback(
            "Register #18",
            &[
                ("Window vertical mode", &self.registers.window_vertical_mode.to_string()),
                ("Window Y", &self.registers.window_y_position.to_string()),
            ],
        );

        callback("Registers #19-20", &[("DMA length", &self.registers.dma_length.to_string())]);

        callback(
            "Registers #21-23",
            &[
                ("DMA source address", &format!("${:06X}", self.registers.dma_source_address)),
                ("DMA mode", &self.registers.dma_mode.to_string()),
            ],
        );

        callback(
            "Debug Register",
            &[
                ("Display disabled", bool_str(self.debug_register.display_disabled)),
                ("Forced layer", &self.debug_register.forced_plane.to_string()),
            ],
        );
    }

    pub fn copy_sprite_attributes(
        &self,
        out: &mut [SpriteAttributeEntry],
    ) -> CopySpriteAttributesResult {
        let h_display_size = self.registers.horizontal_display_size;
        let base_sprite_table_addr = self.registers.sprite_attribute_table_base_addr
            & h_display_size.sprite_attribute_table_mask();
        let len = h_display_size.sprite_table_len();

        let interlacing_mode = self.registers.interlacing_mode;
        let y_mask = sprites::y_position_mask(interlacing_mode);

        for i in 0..len {
            let sprite_table_addr = base_sprite_table_addr.wrapping_add(8 * i) as usize;
            let data = SpriteData::create(
                self.cached_sprite_attributes[i as usize],
                &self.vram[sprite_table_addr + 4..sprite_table_addr + 8],
            );

            out[i as usize] = SpriteAttributeEntry {
                tile_number: data.pattern_generator,
                x: data.h_position,
                y: data.v_position & y_mask,
                h_cells: data.h_size_cells,
                v_cells: data.v_size_cells,
                palette: data.palette,
                priority: data.priority,
                h_flip: data.horizontal_flip,
                v_flip: data.vertical_flip,
                link: data.link_data,
            };
        }

        CopySpriteAttributesResult {
            sprite_table_len: len,
            top_left_x: sprites::SPRITE_H_DISPLAY_START,
            top_left_y: interlacing_mode.sprite_display_top(),
        }
    }

    pub fn debug_vram_view(&mut self) -> impl DebugMemoryView {
        DebugBytesView(self.vram.as_mut_slice())
    }

    pub fn debug_cram_view(&mut self) -> impl DebugMemoryView {
        DebugWordsView(self.cram.as_mut_slice(), Endian::Big)
    }

    pub fn debug_vsram_view(&mut self) -> impl DebugMemoryView {
        DebugWordsView(self.vsram.as_mut_slice(), Endian::Big)
    }

    #[must_use]
    pub fn internal_state(&self) -> &VdpInternalDebugState {
        &self.internal_state
    }
}

fn bool_str(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

fn parse_gen_color(gen_color: u16, modifier: ColorModifier, tables: &ColorTables) -> Color {
    let r = ((gen_color >> 1) & 0x07) as u8;
    let g = ((gen_color >> 5) & 0x07) as u8;
    let b = ((gen_color >> 9) & 0x07) as u8;
    colors::gen_to_rgba(r, g, b, 255, modifier, tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_plane_image_decodes_name_table_tiles_with_transparency() {
        let mut vram = [0; 64 * 1024];
        let mut cram = [0; 64];
        let mut registers = Registers::new();
        registers.scroll_a_base_nt_addr = 0x4000;
        registers.scroll_b_base_nt_addr = 0x2000;
        vram[0x4000..0x4002].copy_from_slice(&1_u16.to_be_bytes());
        vram[0x2000..0x2002].copy_from_slice(&1_u16.to_be_bytes());
        for row in 0..8 {
            vram[32 + row * 4..32 + row * 4 + 4].fill(0x11);
        }
        cram[1] = 0x000E;

        let (size, plane_a) = VdpDebugState::render_background_plane(
            &vram,
            &cram,
            &ColorTables::NON_LINEAR,
            &registers,
            BackgroundPlane::PlaneA,
        );
        let (_, plane_b) = VdpDebugState::render_background_plane(
            &vram,
            &cram,
            &ColorTables::NON_LINEAR,
            &registers,
            BackgroundPlane::PlaneB,
        );

        assert_eq!(size, FrameSize { width: 256, height: 256 });
        assert_eq!(plane_a[0], Color::rgba(255, 0, 0, 255));
        assert_eq!(plane_a[8], Color::TRANSPARENT);
        assert_eq!(plane_b[0], Color::rgba(255, 0, 0, 255));
    }
}
