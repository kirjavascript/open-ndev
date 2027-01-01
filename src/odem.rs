use crate::ditousb::{self, DiDevice, DI_CTRL_BUSY, DI_CTRL_COVER, DI_CTRL_DEINTCB, DI_CTRL_EJECT};
use crate::dlffile::DiscFile;
use crate::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
use libc::{pthread_self, pthread_setschedprio, sched_get_priority_max, SCHED_OTHER};

pub const SECTOR_SIZE: u32 = 0x8000;

pub const DI_CMD_INQUIRY: u8 = 0x12;
pub const DI_CMD_REPORT_KEY: u8 = 0xA4;
pub const DI_CMD_READ: u8 = 0xA8;
pub const DI_CMD_SEEK: u8 = 0xAB;
pub const DI_CMD_READ_DVD_STRUCTURE: u8 = 0xAD;
pub const DI_CMD_READ_DVD: u8 = 0xD0;
pub const DI_CMD_READ_DVD_CONFIG: u8 = 0xD1;
pub const DI_CMD_STOP_LASER: u8 = 0xD2;
pub const DI_CMD_OFFSET: u8 = 0xD9;
pub const DI_CMD_READ_DISC_INFO: u8 = 0xDA;
pub const DI_CMD_REQUEST_DISC_STATUS: u8 = 0xDB;
pub const DI_CMD_REQUEST_RETRY_NUM: u8 = 0xDC;
pub const DI_CMD_SET_MAX_ROTATION: u8 = 0xDD;
pub const DI_CMD_SER_MEAS_CONTROL: u8 = 0xDF;
pub const DI_CMD_REQUEST_ERROR: u8 = 0xE0;
pub const DI_CMD_AUDIO_STREAMING: u8 = 0xE1;
pub const DI_CMD_REQUEST_AUDIO_STATUS: u8 = 0xE2;
pub const DI_CMD_MOTOR_STOP_EJECT: u8 = 0xE3;
pub const DI_CMD_AUDIO_BUF_CONFIG: u8 = 0xE4;

pub const DI_ERR_NONE: u32 = 0x00000;
pub const DI_ERR_MOTOR_STOPPED: u32 = 0x20400;
pub const DI_ERR_DISC_ID_NOT_READ: u32 = 0x20401;
pub const DI_ERR_MEDIUM_NOT_PRESENT: u32 = 0x23a00;
#[allow(dead_code)]
pub const DI_ERR_NO_SEEK_COMPLETE: u32 = 0x30200;
pub const DI_ERR_UNRECOVERED_READ: u32 = 0x31100;
pub const DI_ERR_INVALID_OPCODE: u32 = 0x52000;
pub const DI_ERR_AUDIO_BUF_NOT_SET: u32 = 0x52001;
pub const DI_ERR_INVALID_ADDRESS: u32 = 0x52100;
pub const DI_ERR_INVALID_FIELD: u32 = 0x52400;
pub const DI_ERR_INVALID_AUDIO_CMD: u32 = 0x52401;
pub const DI_ERR_TRANSFER_PROTOCOL: u32 = 0x40800;
pub const DI_ERR_END_OF_USER_AREA: u32 = 0x56300;
pub const DI_ERR_MEDIUM_CHANGED: u32 = 0x62800;
pub const DI_ERR_REMOVAL_REQUEST: u32 = 0xb5a01;

const NO_ERROR: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveState {
    Ready = 0,
    CoverOpen = 1,
    MotorStop = 2,
    DiscChange = 3,
    NoDiscId = 4,
    IdNotRead = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum CoverSubstate {
    Closed = 0,
    Opened = 1,
    Closing = 3,
}

struct ReadAheadBuffer {
    data: Vec<u8>,
    addr: u64,
}

#[derive(Default)]
struct WiiBoot {
    step: usize,
    table_seen: bool,
    partition: Option<[u8; 12]>,
    after_reset: bool,
    rebooted: bool,
}

impl WiiBoot {
    const READS: [[u8; 12]; 3] = [
        [DI_CMD_READ, 0, 0, 0x40, 0, 0, 0, 0, 0, 0, 0, 0x20],
        [DI_CMD_READ, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0x60],
        [DI_CMD_READ, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0x20],
    ];

    fn reset(&mut self) {
        self.step = 0;
        self.after_reset = self.table_seen;
    }

    fn observe(&mut self, cmd: &[u8; 12]) {
        let [id, header, table] = Self::READS;
        if self.step == 2 {
            if *cmd == table {
                self.rebooted |= self.after_reset;
                self.table_seen = true;
                self.after_reset = false;
            } else if self.table_seen
                && cmd[..4] == [DI_CMD_READ, 0, 0, 0]
                && cmd[8..] == [0, 0, 2, 0xc0]
            {
                // IOS reopens the game partition at launch. Wii Menu can repeat
                // that sequence after RESET without rereading the partition table.
                self.rebooted |= self.after_reset && self.partition == Some(*cmd);
                self.partition.get_or_insert(*cmd);
                self.after_reset = false;
            }
        }
        self.step = if self.step == 1 && *cmd == header {
            2
        } else {
            usize::from(*cmd == id)
        };
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    pub bytes: u64,
    pub commands: u64,
    pub reads: u64,
    pub errors: u64,
    pub resets: u64,
    pub read_micros: u64,
    pub first_command_ms: Option<u64>,
    pub first_read_ms: Option<u64>,
    pub last_error: Option<u32>,
    pub last_command: Option<u8>,
}

impl Metrics {
    fn record_write(&mut self, expected: usize, result: Result<usize>) -> Result<()> {
        let written = result?;
        self.bytes += written as u64;
        if written != expected {
            return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
        }
        Ok(())
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct EmuState {
    metrics: Metrics,
    read_started: Instant,
    drive_state: DriveState,
    cover_state_start: Option<Instant>,
    eject_requested: bool,
    wii_boot: WiiBoot,
    launcher: Option<(DiscFile, u64)>,
    partition_alias: Option<(u64, u64)>,
    error_code: u32,
    last_error: u32,
    cmd_buf: [u8; 12],
    base_offset: u64,
    read_addr: u64,
    read_remaining: u32,
    read_subcmd: u32,
    disc_size: u64,
    audio_buf_enabled: bool,
    audio_streaming_active: bool,
    audio_streaming_state: u32,
    audio_buf_count: u32,
    audio_buf_size: u32,
    audio_start_addr: u64,
    audio_cur_addr: u64,
    audio_block_len: u32,
    audio_status: u32,
    audio_end_flag: bool,
    cache_valid: bool,
    seek_emulation: bool,
    seek_active: bool,
    seek_start: Option<Instant>,
    seek_target_ticks: Duration,
    last_disc_pos: u64,
    verbose: bool,
    prefetch: Option<ReadAheadBuffer>,
}

impl EmuState {
    fn new() -> Self {
        Self {
            metrics: Metrics::default(),
            read_started: Instant::now(),
            drive_state: DriveState::IdNotRead,
            cover_state_start: None,
            eject_requested: false,
            wii_boot: WiiBoot::default(),
            launcher: None,
            partition_alias: None,
            error_code: NO_ERROR,
            last_error: 0,
            cmd_buf: [0; 12],
            base_offset: 0,
            read_addr: 0,
            read_remaining: 0,
            read_subcmd: 0,
            disc_size: 0,
            audio_buf_enabled: false,
            audio_streaming_active: false,
            audio_streaming_state: 0,
            audio_buf_count: 0,
            audio_buf_size: 0,
            audio_start_addr: 0,
            audio_cur_addr: 0,
            audio_block_len: 0,
            audio_status: 0,
            audio_end_flag: false,
            cache_valid: false,
            seek_emulation: true,
            seek_active: false,
            seek_start: None,
            seek_target_ticks: Duration::ZERO,
            last_disc_pos: 0,
            verbose: false,
            prefetch: None,
        }
    }

    fn observe_boot(&mut self, cmd: &[u8; 12]) -> Option<DiscFile> {
        self.wii_boot.observe(cmd);
        if !self.wii_boot.rebooted {
            return None;
        }
        let (menu, partition) = self.launcher.take()?;
        // IOS can reuse the game's partition offset instead of reading the table again.
        if Some(*cmd) == self.wii_boot.partition {
            self.partition_alias = Some((cmd_get_offset(cmd), partition));
        }
        self.disc_size = menu.get_size();
        self.base_offset = 0;
        self.prefetch = None;
        self.seek_emulation = false;
        Some(menu)
    }

    fn record_command(&mut self, opcode: u8) {
        self.metrics.commands += 1;
        self.metrics.last_command = Some(opcode);
        self.metrics.first_command_ms.get_or_insert_with(unix_ms);
        if opcode == DI_CMD_READ {
            self.read_started = Instant::now();
        }
    }

    fn advance_read(&mut self, chunk: u32) {
        self.read_addr += chunk as u64;
        self.read_remaining -= chunk;
        if self.read_remaining == 0 {
            self.metrics.read_micros += self.read_started.elapsed().as_micros() as u64;
            self.metrics.reads += 1;
            self.metrics.first_read_ms.get_or_insert_with(unix_ms);
        }
    }
}

fn emu_log(state: &EmuState, msg: &str) {
    if state.verbose {
        eprint!("{}", msg);
    }
}

fn cmd_get_offset(cmd: &[u8]) -> u64 {
    let raw = ((cmd[4] as u32) << 24)
        | ((cmd[5] as u32) << 16)
        | ((cmd[6] as u32) << 8)
        | (cmd[7] as u32);
    (raw as u64) * 4
}

fn check_drive_state_for_disc(state: &mut EmuState) -> bool {
    match state.drive_state {
        DriveState::CoverOpen | DriveState::DiscChange => {
            state.error_code = DI_ERR_MEDIUM_NOT_PRESENT;
            false
        }
        DriveState::MotorStop => {
            state.error_code = DI_ERR_MEDIUM_CHANGED;
            false
        }
        DriveState::NoDiscId => {
            state.error_code = DI_ERR_MOTOR_STOPPED;
            false
        }
        DriveState::IdNotRead => {
            state.error_code = DI_ERR_DISC_ID_NOT_READ;
            false
        }
        DriveState::Ready => true,
    }
}

fn cmd_inquiry(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "Inquiry\n");

    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }

    let mut resp = [0u8; 32];
    resp[2] = 2;
    resp[5] = 2;
    resp[3] = 1;
    resp[4] = 0x20;
    resp[6] = 0x11;
    resp[7] = 0x30;
    state.error_code = DI_ERR_NONE;

    if let Err(e) = di.write_fifo(&resp) {
        eprintln!("Inquiry FIFO write failed: {}", e);
        state.error_code = DI_ERR_TRANSFER_PROTOCOL;
        return;
    }
}

fn cmd_read(state: &mut EmuState, cmd: &[u8]) {
    emu_log(state, "Read\n");

    let mut addr = cmd_get_offset(cmd) + state.base_offset;
    if let Some((cached, actual)) = state.partition_alias {
        if cmd == WiiBoot::READS[2] {
            state.partition_alias = None;
        } else if addr >= cached {
            addr = addr - cached + actual;
        }
    }
    let len = ((cmd[8] as u32) << 24)
        | ((cmd[9] as u32) << 16)
        | ((cmd[10] as u32) << 8)
        | ((cmd[11] & 0xE0) as u32);
    let subcmd = (cmd[3] >> 6) as u32;

    if len == 0 || cmd[1] != 0 || cmd[2] != 0 || (cmd[3] & 0x3F) != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }

    if state.verbose && addr == 0 {
        eprintln!("  -> Reading disc header at offset 0");
    }

    match state.drive_state {
        DriveState::CoverOpen | DriveState::DiscChange => {
            state.error_code = DI_ERR_MEDIUM_NOT_PRESENT;
            return;
        }
        DriveState::MotorStop => {
            state.error_code = DI_ERR_MEDIUM_CHANGED;
            return;
        }
        DriveState::NoDiscId => {
            state.error_code = DI_ERR_MOTOR_STOPPED;
            return;
        }
        DriveState::IdNotRead => {
            if subcmd != 1 {
                state.error_code = DI_ERR_DISC_ID_NOT_READ;
                return;
            }
        }
        DriveState::Ready => {}
    }

    if addr + (len as u64) > state.disc_size {
        state.error_code = DI_ERR_INVALID_ADDRESS;
        return;
    }

    // Send all N bytes of disc data. The FPGA counts exactly `len` bytes (per the command)
    // and auto-advances its state machine after the DMA completes on the Wii side.
    // The 4-byte-terminator pattern seen in captures for small reads is actual disc data
    // that happens to be zero (e.g., Wii disc magic area is zero-padded).
    state.read_addr = addr;
    state.read_remaining = len;
    state.read_subcmd = subcmd;
    state.error_code = DI_ERR_NONE;
    state.prefetch = None;

    if state.verbose && addr == 0 && len == 0x20 {
        eprintln!("  -> This is the disc ID read (crucial for disc validation)");
    }

    if state.seek_emulation {
        state.seek_active = true;
        state.seek_start = Some(Instant::now());
        // Use actual seek distance from last disc position so sequential reads
        // pay ~0ms delay instead of up to 50ms based on absolute disc offset.
        let dist = addr.abs_diff(state.last_disc_pos);
        let delay_ms = (dist / (1024 * 1024)).min(50);
        state.seek_target_ticks = Duration::from_millis(delay_ms);
    }
    state.last_disc_pos = addr + len as u64;

    if state.verbose {
        eprintln!(
            "  Addr={:016x} Len={:08x} SubCmd={}",
            addr, len, subcmd
        );
    }
}

fn cmd_seek(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "Seek\n");
    let addr = cmd_get_offset(cmd) + state.base_offset;
    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    if !check_drive_state_for_disc(state) {
        return;
    }
    if addr >= state.disc_size {
        state.error_code = DI_ERR_INVALID_ADDRESS;
        return;
    }
    state.error_code = DI_ERR_NONE;
    if state.seek_emulation {
        let dist = addr.abs_diff(state.last_disc_pos);
        let delay_ms = (dist / (1024 * 1024)).min(50);
        let delay = Duration::from_millis(delay_ms);
        if !delay.is_zero() {
            thread::sleep(delay);
        }
    }
    state.last_disc_pos = addr;
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_read_disc_info(state: &mut EmuState, di: &DiDevice, disc: &DiscFile, cmd: &[u8]) {
    emu_log(state, "ReadDiscInformation\n");
    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;
    // fills the 64-byte response with actual disc header data from the disc image at absolute offset 0 (not base_offset)
    let mut resp = [0u8; 64];
    let _ = disc.read(0, &mut resp);
    let _ = di.write_fifo(&resp);
}

fn cmd_request_disc_status(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "RequestDiscStatus\n");
    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    // USB capture: [drive_state, cover_open_flag, motor_running_flag, reserved]
    // cover_open_flag and motor_running_flag are read live from the control register
    let control = di.get_control().unwrap_or(0);
    let cover_open = ((control & DI_CTRL_COVER) != 0) as u8;
    // BUSY bit clear means motor is running
    let motor_running = ((control & DI_CTRL_BUSY) == 0) as u8;
    let resp = [state.drive_state as u8, cover_open, motor_running, 0u8];
    state.error_code = DI_ERR_NONE;
    let _ = di.write_fifo(&resp);
}

fn cmd_request_retry_number(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "RequestRetryNumber\n");
    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_set_max_rotation(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "SetMaximumRotation\n");
    if (cmd[1] & 3) == 3 || (cmd[1] & 0xFC) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_ser_meas_control(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "SerMeasControl\n");
    if (cmd[1] & 0xFC) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;
    let _ = di.write_fifo(&[0u8; 12]);
}

fn cmd_request_error(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "RequestError\n");
    if cmd[1] != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    let err = state.last_error;
    let resp = [
        state.drive_state as u8,
        (err >> 16) as u8,
        (err >> 8) as u8,
        err as u8,
    ];
    state.last_error = 0;
    let _ = di.write_fifo(&resp);
}

fn cmd_stop_laser(state: &mut EmuState, di: &DiDevice, _cmd: &[u8]) {
    emu_log(state, "StopLaser\n");
    state.error_code = DI_ERR_NONE;
    // Windows ODEM.exe also explicitly resets all audio state on STOP_LASER
    state.audio_streaming_state = 0;
    state.audio_streaming_active = false;
    state.audio_buf_enabled = false;
    state.audio_cur_addr = state.audio_start_addr;
    state.audio_end_flag = false;
    let _ = di.ai_fifo_enable(false);
    let _ = di.ai_fifo_clear();
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_report_key(state: &mut EmuState, cmd: &[u8]) {
    emu_log(state, "ReportKey\n");
    if cmd[2] != 0
        || cmd[3] != 0
        || cmd[4] != 0
        || cmd[8] != 0
        || cmd[9] != 0
        || cmd[10] != 0
        || cmd[11] != 0
    {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    if !check_drive_state_for_disc(state) {
        return;
    }
    state.error_code = DI_ERR_INVALID_OPCODE;
}

fn cmd_read_dvd_structure(state: &mut EmuState, cmd: &[u8]) {
    emu_log(state, "ReadDVDStructure\n");
    if cmd[1] != 0 || cmd[2] != 0 || (cmd[3] & 0x3F) != 0 || cmd[4] != 0 || cmd[8] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_INVALID_OPCODE;
}

fn cmd_read_dvd(state: &mut EmuState, cmd: &[u8]) {
    emu_log(state, "ReadDVD\n");
    if cmd[1] != 0 || cmd[2] != 0 || (cmd[3] & 0x3F) != 0 || cmd[4] != 0 || cmd[8] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    if !check_drive_state_for_disc(state) {
        return;
    }
    state.error_code = DI_ERR_INVALID_OPCODE;
}

fn cmd_read_dvd_config(state: &mut EmuState, cmd: &[u8]) {
    emu_log(state, "ReadDVDConfigration\n");
    if (cmd[1] & 0xFE) != 0
        || cmd[2] != 0
        || cmd[4] != 0
        || cmd[8] != 0
        || cmd[9] != 0
        || cmd[10] != 0
        || cmd[11] != 0
    {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_INVALID_OPCODE;
}

fn cmd_motor_stop_eject(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    motor_stop(state, cmd);
    if state.error_code != DI_ERR_NONE {
        return;
    }
    let _ = di.write_fifo(&[0u8; 4]);
}

fn motor_stop(state: &mut EmuState, cmd: &[u8]) {
    let flags = cmd[1];
    if (flags & 0xED) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;
    if flags & 2 != 0 {
        emu_log(state, "MotorStop(Eject)\n");
        // CoverOpen is transient; the host may still be waiting for the disc switch.
        state.eject_requested = true;
        if state.drive_state != DriveState::CoverOpen {
            state.drive_state = DriveState::CoverOpen;
            state.cover_state_start = Some(Instant::now());
        }
    } else {
        emu_log(state, "MotorStop\n");
    }
}

fn cmd_offset(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "Offset\n");
    let flag = cmd[1];
    if (flag & 0x7F) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;

    if (flag & 0x80) == 0 {
        let addr = cmd_get_offset(cmd) & !0x7FFFu64;
        state.cache_valid = false;
        state.audio_streaming_state = 0;
        state.base_offset = addr;
        state.prefetch = None;
        let _ = di.ai_fifo_enable(false);
        let _ = di.ai_fifo_clear();
        if state.verbose {
            eprintln!("  BaseOffset={:016x}", state.base_offset);
        }
    }
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_audio_buf_config(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "AudioBufferConfig\n");
    if !state.audio_buf_enabled {
        state.error_code = DI_ERR_INVALID_OPCODE;
        return;
    }
    let flags = cmd[1];
    let params = cmd[3];
    let mut buf_count = (params >> 4) as u32;
    let buf_size_raw = (params & 0x0F) as u32;

    if (flags & 0xFE) != 0 || cmd[2] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    if buf_count == 0 {
        buf_count = 1;
    } else if buf_count > 2 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    state.error_code = DI_ERR_NONE;

    if (flags & 1) == 0 {
        state.audio_streaming_active = false;
        let _ = di.write_fifo(&[0u8; 4]);
        return;
    }

    state.audio_streaming_active = true;
    state.audio_buf_count = buf_count;

    let buf_size = if buf_size_raw == 0 {
        10
    } else if !(4..=10).contains(&buf_size_raw) {
        let resp = [0x01u8, 0, 0, 0];
        let _ = di.write_fifo(&resp);
        return;
    } else {
        buf_size_raw
    };
    state.audio_buf_size = buf_size;
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_audio_streaming(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "AudioStreaming\n");
    let subcmd = cmd[1] & 3;
    let addr = (cmd_get_offset(cmd) & !0x1FFFu64) + state.base_offset;
    state.audio_start_addr = addr;

    let block_len = (((cmd[8] as u32) << 16) | ((cmd[9] as u32) << 8) | ((cmd[10] & 0xF8) as u32))
        << 8;
    state.audio_block_len = block_len;
    state.audio_status = 0;

    if (cmd[1] & 0xFC) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }

    match state.drive_state {
        DriveState::CoverOpen | DriveState::DiscChange => {
            state.error_code = DI_ERR_MEDIUM_NOT_PRESENT;
            return;
        }
        DriveState::MotorStop => {
            state.error_code = DI_ERR_MEDIUM_CHANGED;
            return;
        }
        DriveState::NoDiscId => {
            state.error_code = DI_ERR_MOTOR_STOPPED;
            return;
        }
        DriveState::IdNotRead => {
            state.error_code = DI_ERR_DISC_ID_NOT_READ;
            return;
        }
        DriveState::Ready => {}
    }

    if !state.audio_streaming_active {
        state.error_code = DI_ERR_AUDIO_BUF_NOT_SET;
        return;
    }

    match subcmd {
        0 => {
            if state.audio_streaming_state != 1 || state.audio_block_len != 0 {
                if addr >= state.disc_size {
                    state.error_code = DI_ERR_INVALID_ADDRESS;
                    return;
                }
                state.error_code = DI_ERR_NONE;
                state.audio_end_flag = false;
                if state.audio_streaming_state == 0 {
                    let _ = di.ai_fifo_enable(false);
                    let _ = di.ai_fifo_clear();
                    state.audio_streaming_state = 1;
                    state.audio_cur_addr = addr;
                    let _ = di.ai_fifo_enable(true);
                }
            }
        }
        1 => {
            state.error_code = DI_ERR_NONE;
            state.audio_streaming_state = 0;
            let _ = di.ai_fifo_enable(false);
            let _ = di.ai_fifo_clear();
        }
        2 | 3 => {
            state.error_code = DI_ERR_INVALID_AUDIO_CMD;
            return;
        }
        _ => {}
    }
    let _ = di.write_fifo(&[0u8; 4]);
}

fn cmd_request_audio_status(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    emu_log(state, "RequestAudioStatus\n");
    let subcmd = cmd[1] & 3;
    if (cmd[1] & 0xFC) != 0 || cmd[2] != 0 || cmd[3] != 0 {
        state.error_code = DI_ERR_INVALID_FIELD;
        return;
    }
    if !check_drive_state_for_disc(state) {
        return;
    }
    if !state.audio_streaming_active {
        state.error_code = DI_ERR_AUDIO_BUF_NOT_SET;
        return;
    }
    state.error_code = DI_ERR_NONE;
    let resp: [u8; 4] = match subcmd {
        0 => [
            (state.audio_status >> 8) as u8,
            state.audio_status as u8,
            state.audio_end_flag as u8,
            state.audio_streaming_state as u8,
        ],
        1 => {
            // return current playback position (live audio_cur_addr, scaled back to word units)
            let a = state.audio_cur_addr / 4;
            [(a >> 24) as u8, (a >> 16) as u8, (a >> 8) as u8, a as u8]
        }
        2 => {
            let a = state.audio_start_addr / 4;
            [(a >> 24) as u8, (a >> 16) as u8, (a >> 8) as u8, a as u8]
        }
        3 => {
            let bl = state.audio_block_len;
            [
                (bl >> 24) as u8,
                (bl >> 16) as u8,
                (bl >> 8) as u8,
                bl as u8,
            ]
        }
        _ => [0; 4],
    };
    let _ = di.write_fifo(&resp);
}

fn cmd_default_handler(state: &mut EmuState, di: &DiDevice, cmd: &[u8]) {
    if cmd[0] == 0xF0 && cmd[1] == 0xFF {
        let resp = [0u8; 4];
        match cmd[2] {
            0x00 => {
                let _ = di.set_control_ex(0, DI_CTRL_COVER);
                let _ = di.write_fifo(&resp);
                emu_log(state, "Test COVER=0\n");
            }
            0x01 => {
                let _ = di.set_control_ex(DI_CTRL_COVER, 0);
                let _ = di.write_fifo(&resp);
                emu_log(state, "Test COVER=1\n");
            }
            0x02 => {
                let _ = di.set_control_ex(0, DI_CTRL_EJECT);
                let _ = di.write_fifo(&resp);
                emu_log(state, "Test EJECT=0\n");
            }
            0x03 => {
                let _ = di.set_control_ex(DI_CTRL_EJECT, 0);
                let _ = di.write_fifo(&resp);
                emu_log(state, "Test EJECT=1\n");
            }
            _ => {}
        }
    }
}

fn update_cover_animation(state: &mut EmuState) {
    if state.drive_state == DriveState::CoverOpen {
        if let Some(start_time) = state.cover_state_start {
            // ODEM.exe uses 2000ms cover open animation delay
            if start_time.elapsed() >= Duration::from_millis(2000) {
                state.drive_state = DriveState::DiscChange;
                state.cover_state_start = None;
            }
        }
    } else if state.drive_state == DriveState::DiscChange {
        state.drive_state = DriveState::MotorStop;
        state.cover_state_start = None;
    }
}

fn dispatch_command(state: &mut EmuState, di: &DiDevice, disc: &DiscFile, cmd: &[u8]) {
    let _ = di.set_control_ex(DI_CTRL_DEINTCB, 0);

    match cmd[0] {
        DI_CMD_INQUIRY => cmd_inquiry(state, di, cmd),
        DI_CMD_REPORT_KEY => cmd_report_key(state, cmd),
        DI_CMD_READ => cmd_read(state, cmd),
        DI_CMD_SEEK => cmd_seek(state, di, cmd),
        DI_CMD_READ_DVD_STRUCTURE => cmd_read_dvd_structure(state, cmd),
        DI_CMD_READ_DVD => cmd_read_dvd(state, cmd),
        DI_CMD_READ_DVD_CONFIG => cmd_read_dvd_config(state, cmd),
        DI_CMD_STOP_LASER => cmd_stop_laser(state, di, cmd),
        DI_CMD_OFFSET => cmd_offset(state, di, cmd),
        DI_CMD_READ_DISC_INFO => cmd_read_disc_info(state, di, disc, cmd),
        DI_CMD_REQUEST_DISC_STATUS => cmd_request_disc_status(state, di, cmd),
        DI_CMD_REQUEST_RETRY_NUM => cmd_request_retry_number(state, di, cmd),
        DI_CMD_SET_MAX_ROTATION => cmd_set_max_rotation(state, di, cmd),
        DI_CMD_SER_MEAS_CONTROL => cmd_ser_meas_control(state, di, cmd),
        DI_CMD_REQUEST_ERROR => cmd_request_error(state, di, cmd),
        DI_CMD_AUDIO_STREAMING => cmd_audio_streaming(state, di, cmd),
        DI_CMD_REQUEST_AUDIO_STATUS => cmd_request_audio_status(state, di, cmd),
        DI_CMD_MOTOR_STOP_EJECT => cmd_motor_stop_eject(state, di, cmd),
        DI_CMD_AUDIO_BUF_CONFIG => cmd_audio_buf_config(state, di, cmd),
        _ => cmd_default_handler(state, di, cmd),
    }
}

fn handle_read_transfer(
    state: &mut EmuState,
    di: &DiDevice,
    disc: &DiscFile,
) {
    if state.read_remaining == 0 {
        return;
    }

    if state.drive_state == DriveState::CoverOpen {
        state.error_code = DI_ERR_REMOVAL_REQUEST;
        state.read_remaining = 0;
        return;
    }
    if state.drive_state == DriveState::NoDiscId {
        state.error_code = DI_ERR_MOTOR_STOPPED;
        state.read_remaining = 0;
        return;
    }

    // boost thread priority for the disc streaming operation.
    #[cfg(target_os = "linux")]
    let old_prio = unsafe {
        let thread = pthread_self();
        let mut policy = 0i32;
        let mut sp = libc::sched_param { sched_priority: 0 };
        libc::pthread_getschedparam(thread, &mut policy, &mut sp);
        let old = sp.sched_priority;
        let max_prio = sched_get_priority_max(SCHED_OTHER);
        if max_prio > 0 {
            let _ = pthread_setschedprio(thread, max_prio);
        }
        old
    };

    let chunk = (SECTOR_SIZE - (state.read_addr as u32 & (SECTOR_SIZE - 1)))
        .min(state.read_remaining);

    if state.read_addr >= state.disc_size {
        let zero_buf = vec![0u8; chunk as usize];
        state.error_code = DI_ERR_END_OF_USER_AREA;
        let _ = di.write_fifo(&zero_buf);
        state.read_remaining = 0;
        return;
    }

    // check read-ahead cache
    let buf = if let Some(ref pf) = state.prefetch {
        if pf.addr == state.read_addr && pf.data.len() >= chunk as usize {
            Some(pf.data[..chunk as usize].to_vec())
        } else {
            None
        }
    } else {
        None
    };

    let buf = match buf {
        Some(cached) => {
            state.prefetch = None;
            cached
        }
        None => {
            state.prefetch = None;
            let mut buf = vec![0u8; chunk as usize];
            let avail = (state.disc_size - state.read_addr).min(chunk as u64) as usize;
            match disc.read(state.read_addr, &mut buf[..avail]) {
                Ok(bytes_read) => {
                    if bytes_read < chunk as usize {
                        buf[bytes_read..].fill(0);
                    }
                    if state.verbose && state.read_addr == 0 && bytes_read >= 32 {
                        eprintln!("  -> Disc header data:");
                        eprintln!(
                            "     Game ID: {} {} {} {} {} {}",
                            buf[0] as char, buf[1] as char, buf[2] as char,
                            buf[3] as char, buf[4] as char, buf[5] as char
                        );
                        eprintln!("     Disc num: {}, Disc ver: {}", buf[6], buf[7]);
                        let wii_magic = ((buf[0x18] as u32) << 24)
                            | ((buf[0x19] as u32) << 16)
                            | ((buf[0x1A] as u32) << 8)
                            | (buf[0x1B] as u32);
                        let disc_kind = if wii_magic == 0x5D1C9EA3 { "Wii" }
                            else if ((buf[0x1C] as u32) << 24 | (buf[0x1D] as u32) << 16
                                | (buf[0x1E] as u32) << 8 | buf[0x1F] as u32) == 0xC2339F3D { "GCN" }
                            else { "unknown" };
                        eprintln!("     Wii magic: 0x{:08X} ({})", wii_magic, disc_kind);
                    }
                }
                Err(_) => {
                    state.error_code = DI_ERR_UNRECOVERED_READ;
                    state.read_remaining = 0;
                    return;
                }
            }
            buf
        }
    };

    // DiDevice::write_fifo discards the byte count, including short writes.
    let mut write = |data: &[u8]| {
        let result = di.usb.bulk_write(di.ep_fifo_out, data);
        state.metrics.record_write(data.len(), result)
    };
    if state.seek_active {
        if let Some(start) = state.seek_start.take() {
            let elapsed = start.elapsed();
            if elapsed < state.seek_target_ticks {
                let remaining = state.seek_target_ticks - elapsed;
                if chunk > 8 {
                    let split = chunk as usize - 4;
                    match write(&buf[..split]) {
                        Ok(()) => {}
                        Err(e) => {
                            eprintln!("FIFO WRITE FAILED (seek1): {}", e);
                            state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                            state.read_remaining = 0;
                            return;
                        }
                    }
                    thread::sleep(remaining);
                    match write(&buf[split..]) {
                        Ok(()) => {}
                        Err(e) => {
                            eprintln!("FIFO WRITE FAILED (seek2): {}", e);
                            state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                            state.read_remaining = 0;
                            return;
                        }
                    }
                } else {
                    thread::sleep(remaining);
                    match write(&buf) {
                        Ok(()) => {}
                        Err(e) => {
                            eprintln!("FIFO WRITE FAILED (seek3): {}", e);
                            state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                            state.read_remaining = 0;
                            return;
                        }
                    }
                }
            } else {
                match write(&buf) {
                    Ok(()) => {}
                    Err(e) => {
                        eprintln!("FIFO WRITE FAILED (seek4): {}", e);
                        state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                        state.read_remaining = 0;
                        return;
                    }
                }
            }
        } else {
            match write(&buf) {
                Ok(()) => {}
                Err(e) => {
                    eprintln!("FIFO WRITE FAILED (seek5): {}", e);
                    state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                    state.read_remaining = 0;
                    return;
                }
            }
        }
        state.seek_active = false;
    } else {
        if state.verbose {
            eprintln!("WriteDIFifo:Len={:08X}", chunk);
        }
        match write(&buf) {
            Ok(()) => {}
            Err(e) => {
                eprintln!(
                    "FIFO WRITE FAILED: {} (addr=0x{:x}, chunk=0x{:x})",
                    e, state.read_addr, chunk
                );
                state.error_code = DI_ERR_TRANSFER_PROTOCOL;
                state.read_remaining = 0;
                return;
            }
        }
    }

    state.advance_read(chunk);

    // prefetch next chunk while FPGA processes current one
    if state.read_remaining > 0 {
        let next_addr = state.read_addr;
        let next_chunk = (SECTOR_SIZE - (next_addr as u32 & (SECTOR_SIZE - 1)))
            .min(state.read_remaining) as usize;
        if next_addr < state.disc_size {
            let mut prefetch_data = vec![0u8; next_chunk];
            let avail = (state.disc_size - next_addr).min(next_chunk as u64) as usize;
            if disc.read(next_addr, &mut prefetch_data[..avail]).is_ok() {
                state.prefetch = Some(ReadAheadBuffer {
                    data: prefetch_data,
                    addr: next_addr,
                });
            }
        }
    }

    if state.read_remaining == 0 {
        if state.read_subcmd == 1 {
            state.drive_state = DriveState::Ready;
            state.audio_buf_enabled = true;
        }
    }

    // restore original thread priority
    #[cfg(target_os = "linux")]
    unsafe {
        let thread = pthread_self();
        let _ = pthread_setschedprio(thread, old_prio);
    }
}

fn handle_audio_transfer(state: &mut EmuState, di: &DiDevice, disc: &DiscFile) {
    if state.audio_streaming_state != 1 || state.audio_block_len == 0 {
        return;
    }
    if state.audio_cur_addr >= state.disc_size {
        state.audio_streaming_state = 0;
        let _ = di.ai_fifo_enable(false);
        return;
    }

    // Serve one block of audio data to the AI FIFO
    let chunk = (state.audio_block_len as usize).min(SECTOR_SIZE as usize);
    let mut buf = vec![0u8; chunk];
    let avail = (state.disc_size - state.audio_cur_addr).min(chunk as u64) as usize;

    if disc.read(state.audio_cur_addr, &mut buf[..avail]).is_err() {
        state.audio_streaming_state = 0;
        let _ = di.ai_fifo_enable(false);
        return;
    }

    if di.write_ai_fifo(&buf).is_err() {
        state.audio_streaming_state = 0;
        let _ = di.ai_fifo_enable(false);
        return;
    }

    state.audio_cur_addr += chunk as u64;

    // wrap within the configured buffer window
    let buf_window = (state.audio_buf_count as u64)
        * (state.audio_buf_size as u64)
        * SECTOR_SIZE as u64;
    if buf_window > 0 && state.audio_cur_addr >= state.audio_start_addr + buf_window {
        state.audio_cur_addr = state.audio_start_addr;
        state.audio_end_flag = true;
    }
}

fn handle_error_response(state: &mut EmuState, di: &DiDevice) {
    if state.error_code == NO_ERROR {
        return;
    }
    if state.error_code != 0 {
        state.metrics.errors += 1;
        state.metrics.last_error = Some(state.error_code);
        let _ = di.set_control_ex(0, DI_CTRL_DEINTCB);
        let _ = di.set_control_ex(0, DI_CTRL_BUSY);
        if state.verbose {
            let msg = match state.error_code {
                DI_ERR_MOTOR_STOPPED => "Motor stopped",
                DI_ERR_DISC_ID_NOT_READ => "Disc ID not read",
                DI_ERR_MEDIUM_NOT_PRESENT => "Medium not present",
                DI_ERR_UNRECOVERED_READ => "Unrecovered read error",
                DI_ERR_INVALID_OPCODE => "Invalid command operation code",
                DI_ERR_TRANSFER_PROTOCOL => "Transfer protocol error",
                DI_ERR_INVALID_ADDRESS => "Address out of range",
                DI_ERR_INVALID_FIELD => "Invalid field in command packet",
                DI_ERR_INVALID_AUDIO_CMD => "Invalid audio command",
                DI_ERR_END_OF_USER_AREA => "End of user area",
                DI_ERR_MEDIUM_CHANGED => "Medium may have changed",
                DI_ERR_REMOVAL_REQUEST => "Operator medium removal request",
                DI_ERR_AUDIO_BUF_NOT_SET => "Audio buffer not set",
                _ => "Unknown error",
            };
            eprintln!("{} (Error:{:06X})", msg, state.error_code);
        }
    }
    state.last_error = state.error_code;
    state.error_code = NO_ERROR;
}

fn handle_reset(state: &mut EmuState, di: &DiDevice) {
    eprintln!("  RESET: Starting reset sequence...");
    state.metrics.resets += 1;
    state.wii_boot.reset();
    match state.drive_state {
        DriveState::Ready | DriveState::MotorStop | DriveState::NoDiscId => {
            state.drive_state = DriveState::IdNotRead;
        }
        _ => {}
    }
    state.error_code = NO_ERROR;
    state.last_error = 0;
    state.read_remaining = 0;
    state.audio_buf_enabled = false;
    state.audio_streaming_active = false;
    state.audio_streaming_state = 0;
    state.audio_end_flag = false;
    state.cache_valid = false;
    state.seek_active = false;
    state.prefetch = None;

    let _ = di.fifo_clear();
    let _ = di.fifo_enable(true);
    let _ = di.ai_fifo_clear();
    let _ = di.ai_fifo_enable(true);
    let _ = di.set_control_ex(DI_CTRL_DEINTCB | 0x02, DI_CTRL_BUSY);
    eprintln!("  RESET: Complete");
}

pub struct Odem {
    running: Arc<AtomicBool>,
    state: Arc<Mutex<EmuState>>,
    thread: Option<thread::JoinHandle<()>>,
}

pub fn create(di: ditousb::DiDevice, disc: DiscFile) -> Result<Odem> {
    create_with_start(di, disc, false)
}

#[derive(Clone, Copy)]
pub enum Insertion {
    Game,
    Launcher,
}

impl Insertion {
    pub fn duration(self) -> Duration {
        match self {
            Self::Game => Duration::from_secs(2),
            // Allow the initial cover event (~200 ms) to clear before closing.
            Self::Launcher => Duration::from_millis(300),
        }
    }
}

pub fn create_with_start(
    di: ditousb::DiDevice,
    disc: DiscFile,
    verbose: bool,
) -> Result<Odem> {
    create_with_insertion(di, disc, verbose, Insertion::Game)
}

pub fn create_with_insertion(
    di: ditousb::DiDevice,
    disc: DiscFile,
    verbose: bool,
    insertion: Insertion,
) -> Result<Odem> {
    let running = Arc::new(AtomicBool::new(true));
    let state = Arc::new(Mutex::new(EmuState::new()));
    {
        let mut s = state.lock().unwrap();
        s.verbose = verbose;
        s.seek_emulation = matches!(insertion, Insertion::Game);
    }

    let running_clone = running.clone();
    let state_clone = state.clone();

    let thread = thread::spawn(move || {
        emulator_thread(running_clone, state_clone, di, disc, insertion.duration());
    });

    Ok(Odem {
        running,
        state,
        thread: Some(thread),
    })
}

// The FPGA retains the previous command across reset. Only active-low STATUS
// bit 7 signals a new request, even when the command bytes are identical.
fn command_pending(status: u8, read_remaining: u32) -> bool {
    status & 0x80 == 0 && read_remaining == 0
}

// ODEM services these active-low events individually before RESET and INQUIRY.
fn pending_event(status: u8) -> u8 {
    let pending = !status & 0x17;
    pending & pending.wrapping_neg()
}

// The FPGA also signals EJECT during the simulated cover animation.
fn eject_pressed(event: u8, inserting: bool) -> bool {
    event == 0x10 && !inserting
}

#[allow(clippy::if_same_then_else)]
fn emulator_thread(
    running: Arc<AtomicBool>,
    state: Arc<Mutex<EmuState>>,
    di: DiDevice,
    mut disc: DiscFile,
    cover_delay: Duration,
) {
    let verbose = state.lock().unwrap().verbose;

    let hw_version = match di.read_register(0x1E, 1) {
        Ok(data) => u16::from_le_bytes([data[0], data[1]]),
        Err(e) => {
            if verbose {
                eprintln!("Failed to read HW version: {}", e);
            }
            running.store(false, Ordering::SeqCst);
            return;
        }
    };
    if verbose {
        eprintln!("FPGA version: 0x{:04X}", hw_version);
        eprintln!("Endpoints ({}):", di.usb.num_endpoints);
        for i in 0..di.usb.num_endpoints as usize {
            let addr = di.usb.ep_addrs[i];
            let dir = if addr & 0x80 != 0 { "IN" } else { "OUT" };
            eprintln!("  EP 0x{:02X} ({})", addr, dir);
        }
        eprintln!(
            "cmd_out=0x{:02X} cmd_in=0x{:02X} fifo_out=0x{:02X} ai_fifo_out=0x{:02X}",
            di.ep_cmd_out, di.ep_cmd_in, di.ep_fifo_out, di.ep_ai_fifo_out
        );
    }

    let disc_size = disc.get_size();
    {
        let mut s = state.lock().unwrap();
        s.disc_size = disc_size;
    }
    if verbose {
        eprintln!("Disc size: {} bytes", disc_size);
    }

    {
        let mut s = state.lock().unwrap();

        let _ = di.set_status(0xFFFF);
        let _ = di.set_control(0x3E);
        let _ = di.fifo_clear();
        let _ = di.fifo_enable(true);
        let _ = di.ai_fifo_enable(false);
        let _ = di.ai_fifo_clear();
        let _ = di.set_control_ex(0, 0x08);
        if verbose {
            if let Ok(d) = di.read_register(0x10, 1) {
                eprintln!(
                    "  reg 0x10 after fifo_enable(true) = 0x{:04X}",
                    u16::from_le_bytes([d[0], d[1]])
                );
            }
        }

        s.error_code = NO_ERROR;
        s.last_error = 0;
        s.read_remaining = 0;
        s.audio_buf_enabled = false;
        s.audio_streaming_active = false;
        s.audio_streaming_state = 0;
        s.audio_end_flag = false;
        s.cache_valid = false;
        s.drive_state = DriveState::IdNotRead;
    }
    if verbose {
        eprintln!("Emulator started");
    }

    if verbose {
        eprintln!("Simulating disc insert...");
    }
    // The FPGA can signal events during the cover animation.
    let _ = di.set_control(0x26);
    let start = Instant::now();
    let mut inserting = true;
    let mut trace_startup = verbose;
    let mut previous = None;
    // track last time we saw activity (command or audio) to decide idle sleep strategy
    let mut last_active = Instant::now();

    while running.load(Ordering::SeqCst) {
        // capture: poll reg 0x0000 with count=16 (32 bytes)
        let buf = match di.read_register(0x00, 16) {
            Ok(data) => data,
            Err(e) => {
                if verbose {
                    eprintln!("Status read failed: {}", e);
                }
                break;
            }
        };

        if trace_startup {
            let registers = (buf[12], buf[14], buf[16]);
            if previous != Some(registers) {
                eprintln!(
                    "DI +{}ms status={:02X} ctrl={:02X} fifo={:02X}",
                    start.elapsed().as_millis(),
                    buf[12],
                    buf[14],
                    buf[16]
                );
                previous = Some(registers);
            }
        }

        let event = pending_event(buf[12]);
        if event != 0 {
            let _ = di.set_status(u16::from(event));
            if eject_pressed(event, inserting) {
                let mut s = state.lock().unwrap();
                s.eject_requested = true;
                emu_log(&s, "Eject button pressed\n");
            }
            continue;
        }

        let mut s = state.lock().unwrap();

        // Acknowledge only RESET so a pending INQUIRY survives insertion.
        if buf[12] & 0x40 == 0 {
            let _ = di.set_status(0x40);
            handle_reset(&mut s, &di);
            continue;
        }

        if inserting && start.elapsed() >= cover_delay {
            let _ = di.set_control(0x3E);
            inserting = false;
        }

        if buf[..2] == [0, 0] {
            if s.audio_streaming_state == 1 {
                handle_audio_transfer(&mut s, &di, &disc);
                last_active = Instant::now();
            }
            drop(s);
            // during active disc streaming the Wii re-issues commands in <1ms; sleeping
            // here adds that latency directly to every sector. spin-poll (USB round-trip
            // alone is ~0.5ms) while recently active, fall back to 1ms sleep when idle
            if last_active.elapsed() > Duration::from_millis(50) {
                thread::sleep(Duration::from_millis(1));
            }
            continue;
        }

        let is_new_cmd = command_pending(buf[12], s.read_remaining);
        let mut cmd = [0u8; 12];
        cmd.copy_from_slice(&buf[..12]);

        if verbose && is_new_cmd {
            trace_startup = false;
            eprintln!(
                "*** CMD: {:02X} {:02X} {:02X} {:02X} {:02X} {:02X} \
                 {:02X} {:02X} {:02X} {:02X} {:02X} {:02X}",
                cmd[0], cmd[1], cmd[2], cmd[3], cmd[4], cmd[5],
                cmd[6], cmd[7], cmd[8], cmd[9], cmd[10], cmd[11]
            );
        }

        if is_new_cmd {
            if verbose {
                eprintln!("  -> new command (ack_command)");
            }
            s.record_command(cmd[0]);
            let _ = di.ack_command();
            s.cmd_buf = cmd;
            if let Some(menu) = s.observe_boot(&cmd) {
                disc = menu;
                emu_log(&s, "Serving launcher during Wii reboot\n");
            }
        }

        if s.read_remaining != 0 {
            if verbose {
                eprintln!(
                    "  -> data xfer: addr=0x{:x} rem=0x{:x}",
                    s.read_addr, s.read_remaining
                );
            }
            while s.read_remaining != 0 && s.error_code == NO_ERROR {
                handle_read_transfer(&mut s, &di, &disc);
            }
        } else if is_new_cmd {
            dispatch_command(&mut s, &di, &disc, &cmd);
            while s.read_remaining != 0 && s.error_code == NO_ERROR {
                handle_read_transfer(&mut s, &di, &disc);
            }
        }

        if s.error_code != NO_ERROR {
            handle_error_response(&mut s, &di);
        }

        update_cover_animation(&mut s);

        last_active = Instant::now();
        drop(s);
    }

    running.store(false, Ordering::SeqCst);
    if verbose {
        eprintln!("Emulator stopped");
    }
}

impl Odem {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn metrics(&self) -> Metrics {
        self.state.lock().unwrap().metrics
    }

    pub fn set_wii_launcher(&self, menu: DiscFile, partition: u64) {
        self.state.lock().unwrap().launcher = Some((menu, partition));
    }

    pub fn wii_rebooted(&self) -> bool {
        self.state.lock().unwrap().wii_boot.rebooted
    }

    pub fn eject_requested(&self) -> bool {
        self.state.lock().unwrap().eject_requested
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn set_verbose(&self, verbose: bool) {
        let mut s = self.state.lock().unwrap();
        s.verbose = verbose;
    }
}

impl Drop for Odem {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::{command_pending, eject_pressed, motor_stop, pending_event, DriveState, EmuState};

    #[test]
    fn count_one_latency_per_completed_read() {
        let mut s = EmuState::new();
        assert_eq!(s.metrics, super::Metrics::default());
        s.record_command(super::DI_CMD_INQUIRY);
        let first = s.metrics.first_command_ms.unwrap();
        s.record_command(super::DI_CMD_READ);
        s.read_started -= std::time::Duration::from_millis(2);
        s.read_remaining = 64;
        s.metrics.record_write(32, Ok(32)).unwrap();
        s.advance_read(32);
        assert_eq!(s.metrics.bytes, 32);
        assert_eq!(s.metrics.reads, 0);
        assert_eq!(s.metrics.read_micros, 0);
        assert_eq!(s.metrics.first_read_ms, None);

        s.metrics.record_write(32, Ok(32)).unwrap();
        s.advance_read(32);
        assert_eq!(s.metrics.bytes, 64);
        assert_eq!(s.metrics.commands, 2);
        assert_eq!(s.metrics.last_command, Some(super::DI_CMD_READ));
        assert_eq!(s.metrics.first_command_ms, Some(first));
        assert!(s.metrics.first_read_ms.is_some());
        assert_eq!(s.metrics.reads, 1);
        assert!(s.metrics.read_micros >= 2000);
    }

    #[test]
    fn failed_writes_keep_only_delivered_bytes() {
        let mut metrics = super::Metrics::default();
        metrics.record_write(28, Ok(28)).unwrap();
        assert!(metrics
            .record_write(4, Err(crate::NdevError::Timeout))
            .is_err());
        assert_eq!(metrics.bytes, 28);
        assert!(metrics.record_write(32, Ok(12)).is_err());
        assert_eq!(metrics.bytes, 40);
        assert_eq!(metrics.reads, 0);
    }

    #[test]
    fn wii_menu_requires_a_second_boot_after_reset() {
        let mut boot = super::WiiBoot::default();
        let [id, header, table] = super::WiiBoot::READS;
        let inquiry = [0x12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let partition = [0xa8, 0, 0, 0, 3, 0xe0, 0, 0, 0, 0, 2, 0xc0];
        boot.reset();
        boot.reset();
        for cmd in [inquiry, id, header, table, id, header, table] {
            boot.observe(&cmd);
        }
        assert!(!boot.rebooted);
        boot.reset();
        for cmd in [id, header, partition, id, header] {
            boot.observe(&cmd);
        }
        boot.reset();
        boot.observe(&table);
        assert!(!boot.rebooted);
        for cmd in [inquiry, id, header, table] {
            boot.observe(&cmd);
        }
        assert!(boot.rebooted);
    }

    #[test]
    fn galaxy_reopens_the_game_partition_without_the_table() {
        let mut boot = super::WiiBoot::default();
        let [id, header, table] = super::WiiBoot::READS;
        let game = [0xa8, 0, 0, 0, 3, 0xe0, 0, 0, 0, 0, 2, 0xc0];
        let mut other = game;
        other[5] = 0x40;
        for cmd in [id, header, table, game, id, header, game, id, header, game] {
            boot.observe(&cmd);
        }
        assert!(!boot.rebooted);
        boot.reset();
        for cmd in [id, header, other] {
            boot.observe(&cmd);
        }
        assert!(!boot.rebooted);
        boot.reset();
        for cmd in [id, header, game] {
            boot.observe(&cmd);
        }
        assert!(boot.rebooted);
    }

    #[test]
    fn home_return_serves_the_launcher_on_the_first_partition_read() -> crate::Result<()> {
        let image = crate::image::Image::new()?;
        std::fs::File::create(&image.path)?.set_len(0x300000)?;
        let [id, header, table] = super::WiiBoot::READS;
        let game = [0xa8, 0, 0, 0, 3, 0xe0, 0, 0, 0, 0, 2, 0xc0];
        for trigger in [game, table] {
            let mut s = EmuState::new();
            s.launcher = Some((crate::dlffile::open(&image.path)?, 0x50000));
            for cmd in [id, header, table, game, id, header, game] {
                assert!(s.observe_boot(&cmd).is_none());
            }
            s.wii_boot.reset();
            assert!(s.observe_boot(&id).is_none());
            assert!(s.observe_boot(&header).is_none());
            assert!(s.observe_boot(&trigger).is_some());
            s.drive_state = DriveState::Ready;
            super::cmd_read(&mut s, &trigger);
            if trigger == game {
                assert_eq!(s.read_addr, 0x50000);
                let mut tmd = game;
                tmd[7] = 0xb0;
                assert!(s.observe_boot(&tmd).is_none());
                super::cmd_read(&mut s, &tmd);
                assert_eq!(s.read_addr, 0x502c0);
            }
            super::cmd_read(&mut s, &table);
            assert_eq!(s.read_addr, 0x40000);
            assert!(s.partition_alias.is_none());
        }
        Ok(())
    }

    #[test]
    fn front_panel_eject_ignores_disc_insertion_and_reset() {
        assert!(!eject_pressed(pending_event(0xe7), true));
        assert!(!eject_pressed(pending_event(0xb7), false));
        assert!(!eject_pressed(pending_event(0xf3), false));
        assert!(!eject_pressed(pending_event(0xd7), false));
        assert!(eject_pressed(pending_event(0xc7), false));
        assert!(eject_pressed(pending_event(0xe7), false));
    }

    #[test]
    fn only_valid_eject_requests_return_to_menu() {
        let mut state = EmuState::new();
        state.drive_state = DriveState::Ready;
        for cmd in [
            [0xe3, 0, 0, 0],
            [0xe3, 0x10, 0, 0],
            [0xe3, 3, 0, 0],
            [0xe3, 2, 1, 0],
        ] {
            motor_stop(&mut state, &cmd);
            assert!(!state.eject_requested);
            assert_eq!(state.drive_state, DriveState::Ready);
        }
        for flags in [2, 0x12] {
            let mut state = EmuState::new();
            motor_stop(&mut state, &[0xe3, flags, 0, 0]);
            assert_eq!(state.drive_state, DriveState::CoverOpen);
            motor_stop(&mut state, &[0xe3, 0, 0, 0]);
            assert!(state.eject_requested);
        }
    }

    #[test]
    fn service_events_before_reset_without_acknowledging_inquiry() {
        assert_eq!(pending_event(0xf7), 0);
        assert_eq!(pending_event(0xe7), 0x10);
        assert_eq!(pending_event(0xb3), 0x04);
        assert_eq!(pending_event(0xb7), 0);
        let mut status = 0x60;
        for event in [1, 2, 4, 0x10] {
            assert_eq!(pending_event(status), event);
            status |= event;
        }
        assert_eq!(pending_event(status), 0);
        assert!(command_pending(status, 0));
    }

    #[test]
    fn reset_does_not_replay_bi2_before_inquiry() {
        assert!(!command_pending(0xf7, 0));
        assert!(command_pending(0x77, 0));
        assert!(!command_pending(0xd7, 0));
    }

    #[test]
    fn finish_current_read_before_acknowledging_another() {
        assert!(!command_pending(0x57, 8192));
        assert!(command_pending(0x57, 0));
    }
}
