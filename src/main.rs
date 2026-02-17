use image::RgbaImage;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};
use xcap::Monitor;

const ASPECT_WIDTH: u32 = 16;
const ASPECT_HEIGHT: u32 = 9;
const SAMPLE_DEPTH: u32 = 20; // How many pixels deep to sample from the edge
const DOWNSAMPLE_FACTOR: usize = 4; // Only process every Nth pixel for speed
const TARGET_FPS: u64 = 30; // Cap FPS to reduce resource usage. Lower = less CPU/GPU.

struct LedDistribution {
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
}

impl LedDistribution {
    fn from_total(total_leds: u32) -> Self {
        let perimeter = 2 * ASPECT_WIDTH + 2 * ASPECT_HEIGHT; // 16 + 9 + 16 + 9 = 50

        // Distribute LEDs proportionally
        let top = (total_leds * ASPECT_WIDTH) / perimeter;
        let bottom = (total_leds * ASPECT_WIDTH) / perimeter;
        let left = (total_leds * ASPECT_HEIGHT) / perimeter;
        let right = total_leds - top - bottom - left; // Remaining goes to right to handle rounding

        LedDistribution {
            top,
            bottom,
            left,
            right,
        }
    }
}

// Optimized average color calculation
// Inlines the logic to avoid function call overhead in tight loops if possible,
// but for readability we keep it as a function.
// We access the raw buffer directly for speed.
fn average_color_in_region(
    img: &RgbaImage,
    x_start: u32,
    x_end: u32,
    y_start: u32,
    y_end: u32,
) -> (u8, u8, u8) {
    let mut r_sum = 0u64;
    let mut g_sum = 0u64;
    let mut b_sum = 0u64;
    let mut count = 0u64;

    let width = img.width();
    let height = img.height();

    // Bounds checks
    let x_start = x_start.min(width);
    let x_end = x_end.min(width);
    let y_start = y_start.min(height);
    let y_end = y_end.min(height);

    if x_start >= x_end || y_start >= y_end {
        return (0, 0, 0);
    }

    // Direct buffer access is faster than get_pixel
    // The buffer is likely [R, G, B, A, R, G, B, A, ...] or similar depending on xcap/image
    // RgbaImage container uses [R, G, B, A]
    // We iterate with a stride to skip pixels (downsampling)
    
    // To optimized cache locality, we iterate y then x (row major)
    for y in (y_start..y_end).step_by(DOWNSAMPLE_FACTOR) {
        for x in (x_start..x_end).step_by(DOWNSAMPLE_FACTOR) {
            let pixel = img.get_pixel(x, y);
            // Verify if we can just use raw slice for even more speed, 
            // but get_pixel is safer and reasonably fast with LTO.
            // Let's stick to get_pixel for safety with 'image' crate, 
            // or use raw if we really need to squeeze every cycle. 
            // Given "best possible performance", let's use raw index if possible, 
            // but RgbaImage wraps a Vec<u8>.
            
            let [r, g, b, _] = pixel.0;
            r_sum += r as u64;
            g_sum += g as u64;
            b_sum += b as u64;
            count += 1;
        }
    }

    if count == 0 {
        return (0, 0, 0);
    }

    (
        (r_sum / count) as u8,
        (g_sum / count) as u8,
        (b_sum / count) as u8,
    )
}

fn get_edge_colors(
    img: &RgbaImage,
    led_counts: &LedDistribution,
    // pre-allocated vectors to fill
    top_colors: &mut Vec<(u8, u8, u8)>,
    bottom_colors: &mut Vec<(u8, u8, u8)>,
    left_colors: &mut Vec<(u8, u8, u8)>,
    right_colors: &mut Vec<(u8, u8, u8)>,
) {
    let width = img.width();
    let height = img.height();

    // Top
    top_colors.clear();
    let segment_width = width as f32 / led_counts.top as f32;
    for i in 0..led_counts.top {
        let x_start = (i as f32 * segment_width) as u32;
        let x_end = ((i + 1) as f32 * segment_width) as u32;
        top_colors.push(average_color_in_region(img, x_start, x_end, 0, SAMPLE_DEPTH.min(height)));
    }

    // Bottom
    bottom_colors.clear();
    let segment_width = width as f32 / led_counts.bottom as f32;
    for i in 0..led_counts.bottom {
        let x_start = (i as f32 * segment_width) as u32;
        let x_end = ((i + 1) as f32 * segment_width) as u32;
        bottom_colors.push(average_color_in_region(img, x_start, x_end, height.saturating_sub(SAMPLE_DEPTH), height));
    }

    // Left
    left_colors.clear();
    let segment_height = height as f32 / led_counts.left as f32;
    for i in 0..led_counts.left {
        let y_start = (i as f32 * segment_height) as u32;
        let y_end = ((i + 1) as f32 * segment_height) as u32;
        left_colors.push(average_color_in_region(img, 0, SAMPLE_DEPTH.min(width), y_start, y_end));
    }

    // Right
    right_colors.clear();
    let segment_height = height as f32 / led_counts.right as f32;
    for i in 0..led_counts.right {
        let y_start = (i as f32 * segment_height) as u32;
        let y_end = ((i + 1) as f32 * segment_height) as u32;
        right_colors.push(average_color_in_region(img, width.saturating_sub(SAMPLE_DEPTH), width, y_start, y_end));
    }
}

fn print_rectangle_display(
    writer: &mut impl Write,
    top: &[(u8, u8, u8)],
    right: &[(u8, u8, u8)],
    bottom: &[(u8, u8, u8)],
    left: &[(u8, u8, u8)],
    fps: f32,
    led_dist: &LedDistribution,
    total_leds: u32,
) -> io::Result<()> {
    // Clear screen and move cursor to top
    write!(writer, "\x1b[2J\x1b[H")?;
    writeln!(writer, "=== Ambient LED Colors (Press Ctrl+C to stop) ===\n")?;
    writeln!(writer, "Screen representation ({} total LEDs):\n", total_leds)?;

    // Print top edge
    write!(writer, "  ")?;
    for (r, g, b) in top {
        write!(writer, "\x1b[48;2;{};{};{}m  \x1b[0m", r, g, b)?;
    }
    writeln!(writer)?;

    // Print middle rows with left and right edges
    let max_height = left.len().max(right.len());
    for i in 0..max_height {
        // Left edge
        if i < left.len() {
            let (r, g, b) = left[i];
            write!(writer, "\x1b[48;2;{};{};{}m  \x1b[0m", r, g, b)?;
        } else {
            write!(writer, "  ")?;
        }

        // Empty space in the middle
        for _ in 0..top.len() {
            write!(writer, "  ")?;
        }

        // Right edge
        if i < right.len() {
            let (r, g, b) = right[i];
            write!(writer, "\x1b[48;2;{};{};{}m  \x1b[0m", r, g, b)?;
        }
        writeln!(writer)?;
    }

    // Print bottom edge
    write!(writer, "  ")?;
    for (r, g, b) in bottom {
        write!(writer, "\x1b[48;2;{};{};{}m  \x1b[0m", r, g, b)?;
    }
    writeln!(writer)?;

    writeln!(writer, "\nFPS: {:.1}", fps)?;
    writeln!(
        writer,
        "Top: {} | Right: {} | Bottom: {} | Left: {}",
        led_dist.top, led_dist.right, led_dist.bottom, led_dist.left
    )?;

    Ok(())
}

fn main() {
    println!("=== Ambient LED Screen Capture (Optimized) ===");
    println!("Init...");

    // Get total number of LEDs from user
    print!("Enter total number of LEDs in your strip: ");
    io::stdout().flush().unwrap();

    let mut input = String::new();
    io::stdin().read_line(&mut input).unwrap();
    let total_leds: u32 = input.trim().parse().unwrap_or_else(|_| {
        println!("Invalid input, using default of 60 LEDs");
        60
    });

    let distribution = LedDistribution::from_total(total_leds);

    let monitors = Monitor::all().unwrap();
    if monitors.is_empty() {
        eprintln!("No monitors found!");
        return;
    }
    let monitor = &monitors[0];
    println!("Capturing monitor: {:?}", monitor.name());
    
    // Pre-allocate color vectors to avoid allocation in the loop
    let mut top_colors = Vec::with_capacity(distribution.top as usize);
    let mut bottom_colors = Vec::with_capacity(distribution.bottom as usize);
    let mut left_colors = Vec::with_capacity(distribution.left as usize);
    let mut right_colors = Vec::with_capacity(distribution.right as usize);

    // Use buffered stdout for much faster I/O
    let stdout = io::stdout();
    let mut writer = io::BufWriter::with_capacity(8192, stdout.lock());

    let frame_duration = Duration::from_secs(1) / (TARGET_FPS as u32);
    
    // Wait a bit to read the output
    thread::sleep(Duration::from_secs(1));

    loop {
        let start = Instant::now();

        match monitor.capture_image() {
            Ok(image) => {
                get_edge_colors(
                    &image, 
                    &distribution, 
                    &mut top_colors, 
                    &mut bottom_colors, 
                    &mut left_colors, 
                    &mut right_colors
                );

                let loop_time = start.elapsed();
                let fps = 1.0 / loop_time.as_secs_f32().max(0.001); // Prevent div by zero
                
                if let Err(e) = print_rectangle_display(
                    &mut writer,
                    &top_colors,
                    &right_colors,
                    &bottom_colors,
                    &left_colors,
                    fps, // Show actul processing FPS
                    &distribution,
                    total_leds
                ) {
                    eprintln!("Error writing to stdout: {}", e);
                    break;
                }
                
                // Flush the buffer to screen
                writer.flush().unwrap();
            }
            Err(e) => {
                eprintln!("Capture failed: {}", e);
                thread::sleep(Duration::from_millis(100));
            }
        }

        let elapsed = start.elapsed();
        if elapsed < frame_duration {
            thread::sleep(frame_duration - elapsed);
        }
    }
}
