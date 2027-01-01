use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process;

#[allow(dead_code)]
const MAX_FILES: usize = 4096;
const SECTOR_SIZE: u64 = 0x8000;

#[derive(Clone)]
struct FileEntry {
    path: PathBuf,
    #[allow(dead_code)]
    name: String,
    offset: u64,
    size: u64,
    align: u64,
    has_offset: bool,
}

#[derive(Default)]
struct DiskId {
    game_name: String,
    company: String,
    disk_number: u8,
    game_version: u8,
    total_disk: u8,
    disk_info: String,
}

#[derive(Clone)]
struct LbaAlignRule {
    pattern: String,
    align: u64,
}

#[derive(Default)]
struct MakeDlfCtx {
    dvd_root: String,
    ldr_filename: String,
    bi2_filename: String,
    rvl_sys_filename: String,
    dlf_filename: String,
    dsf_filename: String,
    dif_filename: String,
    disk_id: DiskId,
    fst_max_length: u64,
    fst_end_address: u64,
    fst_user_top: u64,
    fst_user_end: u64,
    files: Vec<FileEntry>,
    base_dir: PathBuf,
    verbose: bool,
    platform_wii: bool,
    lba_align: Vec<LbaAlignRule>,
    layout_order: Vec<String>,
}

/// supports `*` (any sequence) and `?` (any char).
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let mut dp = vec![vec![false; n.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=n.len() {
            if p[i - 1] == '*' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[i - 1] == '?' || p[i - 1] == n[j - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[p.len()][n.len()]
}

fn align_up(val: u64, align: u64) -> u64 {
    if align == 0 {
        return val;
    }
    (val + align - 1) & !(align - 1)
}

fn trim_unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn add_file(ctx: &mut MakeDlfCtx, path: &Path, offset: u64, has_offset: bool, align: u64) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    ctx.files.push(FileEntry {
        path: path.to_path_buf(),
        name,
        offset,
        size,
        align,
        has_offset,
    });
}

fn scan_directory(ctx: &mut MakeDlfCtx, dir_path: &Path, _rel_prefix: &str) {
    let entries = match fs::read_dir(dir_path) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Cannot open directory: {}: {}", dir_path.display(), e);
            return;
        }
    };

    let mut items: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    items.sort_by_key(|e| e.file_name());

    for entry in items {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }

        let full_path = entry.path();
        let meta = match fs::metadata(&full_path) {
            Ok(m) => m,
            Err(_) => continue,
        };

        if meta.is_dir() {
            let new_prefix = if _rel_prefix.is_empty() {
                name_str.into_owned()
            } else {
                format!("{}/{}", _rel_prefix, name_str)
            };
            scan_directory(ctx, &full_path, &new_prefix);
        } else if meta.is_file() {
            add_file(ctx, &full_path, 0, false, 0);
        }
    }
}

fn apply_lba_align(ctx: &mut MakeDlfCtx) {
    for rule in &ctx.lba_align.clone() {
        for f in &mut ctx.files {
            if f.align != 0 {
                continue;
            }
            let name = f
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if glob_match(&rule.pattern, &name) {
                f.align = rule.align;
            }
        }
    }
}

fn layout_order_index_list(layout_order: &[String], path: &std::path::Path) -> usize {
    if layout_order.is_empty() {
        return 0;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for (idx, pattern) in layout_order.iter().enumerate() {
        if glob_match(pattern, &name) {
            return idx;
        }
    }
    layout_order.len()
}

#[allow(dead_code)]
fn layout_order_index(ctx: &MakeDlfCtx, path: &std::path::Path) -> usize {
    layout_order_index_list(&ctx.layout_order, path)
}

fn layout_files(ctx: &mut MakeDlfCtx) {
    apply_lba_align(ctx);

    // Extract layout_order before sort to avoid double-borrow
    let layout_order = ctx.layout_order.clone();

    ctx.files.sort_by(|a, b| {
        match (a.has_offset, b.has_offset) {
            (true, true) => a.offset.cmp(&b.offset),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => {
                let oa = layout_order_index_list(&layout_order, &a.path);
                let ob = layout_order_index_list(&layout_order, &b.path);
                oa.cmp(&ob).then_with(|| a.path.cmp(&b.path))
            }
        }
    });

    let mut cursor: u64 = 0;
    for f in &mut ctx.files {
        if f.has_offset {
            cursor = f.offset + align_up(f.size, SECTOR_SIZE);
            continue;
        }
        let align = if f.align > 0 { f.align } else { SECTOR_SIZE };
        cursor = align_up(cursor, align);
        f.offset = cursor;
        f.has_offset = true;
        cursor += align_up(f.size, SECTOR_SIZE);
    }
}

fn write_dlf(ctx: &MakeDlfCtx, output_path: &Path) -> Result<(), String> {
    let mut f = File::create(output_path)
        .map_err(|e| format!("Cannot create: {}: {}", output_path.display(), e))?;

    writeln!(f, "V1.0").map_err(|e| e.to_string())?;

    for entry in &ctx.files {
        let rel = if !ctx.base_dir.as_os_str().is_empty() {
            entry
                .path
                .strip_prefix(&ctx.base_dir)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| entry.path.to_string_lossy().into_owned())
        } else {
            entry.path.to_string_lossy().into_owned()
        };

        if ctx.platform_wii {
            writeln!(f, "0x{:016x} , \"{}\"", entry.offset, rel).map_err(|e| e.to_string())?;
        } else {
            writeln!(f, "0x{:08x} , \"{}\"", entry.offset, rel).map_err(|e| e.to_string())?;
        }
    }

    if ctx.verbose {
        eprintln!("Wrote {} ({} entries)", output_path.display(), ctx.files.len());
    }

    Ok(())
}

fn parse_ddf_section(ctx: &mut MakeDlfCtx, reader: &mut impl BufRead, section: &str) -> bool {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            return true;
        }

        if let Some(eq_pos) = trimmed.find('=') {
            let key = trimmed[..eq_pos].trim();
            let val = trim_unquote(&trimmed[eq_pos + 1..]);

            match section.to_ascii_lowercase().as_str() {
                "input" => match key.to_ascii_lowercase().as_str() {
                    "dvdroot" => ctx.dvd_root = val,
                    "ldrfilename" => ctx.ldr_filename = val,
                    "bi2filename" => ctx.bi2_filename = val,
                    "rvlsysfilename" => ctx.rvl_sys_filename = val,
                    _ => {}
                },
                "output" => match key.to_ascii_lowercase().as_str() {
                    "layoutfilename" => ctx.dlf_filename = val,
                    "systemfilename" => ctx.dsf_filename = val,
                    "fsinfofilename" => ctx.dif_filename = val,
                    _ => {}
                },
                "diskid" => match key.to_ascii_lowercase().as_str() {
                    "gamename" => ctx.disk_id.game_name = val,
                    "company" => ctx.disk_id.company = val,
                    "disknumber" => {
                        ctx.disk_id.disk_number =
                            u8::from_str_radix(val.trim_start_matches("0x"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    "gameversion" => {
                        ctx.disk_id.game_version =
                            u8::from_str_radix(val.trim_start_matches("0x"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    "diskinfo" => ctx.disk_id.disk_info = val,
                    "totaldisk" => {
                        ctx.disk_id.total_disk =
                            u8::from_str_radix(val.trim_start_matches("0x"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    _ => {}
                },
                "lbaalign" => {
                    // Format: N="*.ext",0x8000  (key is ordering number, value is pattern,align)
                    if let Some(comma) = val.rfind(',') {
                        let pattern = trim_unquote(&val[..comma]);
                        let align_str = val[comma + 1..].trim();
                        let align = if align_str.starts_with("0x") || align_str.starts_with("0X") {
                            u64::from_str_radix(&align_str[2..], 16).unwrap_or(SECTOR_SIZE)
                        } else {
                            align_str.parse().unwrap_or(SECTOR_SIZE)
                        };
                        ctx.lba_align.push(LbaAlignRule { pattern, align });
                    }
                }
                "layout" => {
                    // Format: N="*.ext",group  (key is ordering number, value is pattern,group)
                    if let Some(comma) = val.rfind(',') {
                        let pattern = trim_unquote(&val[..comma]);
                        ctx.layout_order.push(pattern);
                    } else {
                        let pattern = trim_unquote(&val);
                        ctx.layout_order.push(pattern);
                    }
                }
                "bb2" => match key.to_ascii_lowercase().as_str() {
                    "fstmaxlength" => {
                        ctx.fst_max_length =
                            u64::from_str_radix(val.trim_start_matches("0x").trim_start_matches("0X"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    "fstendaddress" => {
                        ctx.fst_end_address =
                            u64::from_str_radix(val.trim_start_matches("0x").trim_start_matches("0X"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    "fstusertop" => {
                        ctx.fst_user_top =
                            u64::from_str_radix(val.trim_start_matches("0x").trim_start_matches("0X"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    "fstuserend" => {
                        ctx.fst_user_end =
                            u64::from_str_radix(val.trim_start_matches("0x").trim_start_matches("0X"), 16)
                                .or_else(|_| val.parse())
                                .unwrap_or(0)
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

fn parse_ddf(ctx: &mut MakeDlfCtx, path: &Path) -> Result<(), String> {
    let f = File::open(path).map_err(|e| format!("Cannot open DDF: {}: {}", path.display(), e))?;
    let mut reader = BufReader::new(f);
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => return Err(format!("Read error: {}", e)),
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        if let Some(end) = trimmed.find(']') {
            let section = &trimmed[1..end];
            if !parse_ddf_section(ctx, &mut reader, section) {
                break;
            }
        }
    }
    Ok(())
}

fn usage(prog: &str) {
    eprintln!("Usage: {} [options] <output.dlf> <files...>", prog);
    eprintln!("       {} [options] -ddf <input.ddf> [-o <output.dlf>]", prog);
    eprintln!("\nOptions:");
    eprintln!("  -d <dir>     Scan directory for files");
    eprintln!("  -ddf <file>  Parse DDF definition file");
    eprintln!("  -o <file>    Output DLF file");
    eprintln!("  -w           Wii mode (64-bit offsets)");
    eprintln!("  -a <align>   Default alignment (default: 0x8000)");
    eprintln!("  -v           Verbose output");
    eprintln!("  -h           Show this help");
    eprintln!("\nExamples:");
    eprintln!("  {} -d /path/to/dvdroot output.dlf", prog);
    eprintln!("  {} -ddf game.ddf -o game.dlf", prog);
    eprintln!("  {} output.dlf system.dsf data.bin", prog);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut ctx = MakeDlfCtx::default();

    let mut output: Option<String> = None;
    let mut ddf_path: Option<String> = None;
    let mut scan_dir: Option<String> = None;
    let mut default_align: u64 = SECTOR_SIZE;
    let mut positional_start = args.len();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                usage(&args[0]);
                return;
            }
            "-v" => ctx.verbose = true,
            "-w" => ctx.platform_wii = true,
            "-d" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -d requires an argument");
                    process::exit(1);
                }
                scan_dir = Some(args[i].clone());
            }
            "-ddf" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -ddf requires an argument");
                    process::exit(1);
                }
                ddf_path = Some(args[i].clone());
            }
            "-o" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -o requires an argument");
                    process::exit(1);
                }
                output = Some(args[i].clone());
            }
            "-a" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -a requires an argument");
                    process::exit(1);
                }
                let val = &args[i];
                default_align = if val.starts_with("0x") || val.starts_with("0X") {
                    u64::from_str_radix(&val[2..], 16).unwrap_or(SECTOR_SIZE)
                } else {
                    val.parse().unwrap_or(SECTOR_SIZE)
                };
            }
            other => {
                if other.starts_with('-') {
                    eprintln!("Unknown option: {}", other);
                    usage(&args[0]);
                    process::exit(1);
                }
                positional_start = i;
                break;
            }
        }
        i += 1;
    }

    if let Some(ref ddf) = ddf_path {
        let ddf_parent = Path::new(ddf)
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        ctx.base_dir = ddf_parent;

        if let Err(e) = parse_ddf(&mut ctx, Path::new(ddf)) {
            eprintln!("{}", e);
            process::exit(1);
        }

        if output.is_none() && !ctx.dlf_filename.is_empty() {
            output = Some(ctx.dlf_filename.clone());
        }

        if !ctx.dvd_root.is_empty() {
            let dvd_root = ctx.dvd_root.replace('\\', "/");
            if ctx.verbose {
                eprintln!("Scanning DvdRoot: {}", dvd_root);
            }
            scan_directory(&mut ctx, Path::new(&dvd_root), "");
        }
    }

    if let Some(ref dir) = scan_dir {
        ctx.base_dir = PathBuf::from(dir);
        scan_directory(&mut ctx, Path::new(dir), "");
    }

    let mut pos_idx = positional_start;
    if output.is_none() && pos_idx < args.len() {
        output = Some(args[pos_idx].clone());
        pos_idx += 1;
    }

    while pos_idx < args.len() {
        let p = Path::new(&args[pos_idx]);
        match fs::metadata(p) {
            Ok(m) if m.is_dir() => scan_directory(&mut ctx, p, ""),
            Ok(_) => add_file(&mut ctx, p, 0, false, default_align),
            Err(e) => eprintln!("Cannot stat: {}: {}", args[pos_idx], e),
        }
        pos_idx += 1;
    }

    let output = output.unwrap_or_else(|| {
        eprintln!("Error: no output file specified");
        usage(&args[0]);
        process::exit(1);
    });

    if ctx.files.is_empty() {
        eprintln!("Error: no input files");
        process::exit(1);
    }

    if ctx.base_dir.as_os_str().is_empty() {
        if let Some(parent) = Path::new(&output).parent() {
            ctx.base_dir = parent.to_path_buf();
        }
    }

    for f in &mut ctx.files {
        if f.align == 0 {
            f.align = default_align;
        }
    }

    layout_files(&mut ctx);

    if ctx.verbose {
        eprintln!("\nDisc layout ({} files):", ctx.files.len());
        for f in &ctx.files {
            eprintln!("  0x{:012x}  {:>10}  {}", f.offset, f.size, f.path.display());
        }
        eprintln!();
    }

    if let Err(e) = write_dlf(&ctx, Path::new(&output)) {
        eprintln!("{}", e);
        process::exit(1);
    }
}
