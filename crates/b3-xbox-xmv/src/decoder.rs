//! Pure-Rust Stage-2 Xbox Movie Video (`.xmv`) container header parser and packet demuxer.

/// Expected 4-byte magic identifier inside an `.xmv` file header.
pub const XMV_MAGIC: [u8; 4] = *b"xobX";

/// Size in bytes of the fixed prefix of an `.xmv` file header.
pub const XMV_HEADER_FIXED_SIZE: usize = 36;

/// Size in bytes of each audio stream descriptor entry in an `.xmv` header.
pub const XMV_AUDIO_DESC_SIZE: usize = 12;

/// Bitmask extracting the 24-bit payload size from a packet stream header word.
const XMV_STREAM_SIZE_MASK: u32 = 0x00FF_FFFF;

/// Descriptor for a single multiplexed audio stream declared in an [`XmvHeader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XmvAudioStreamDesc {
    /// Format tag (e.g. `0x0069` for Xbox ADPCM).
    pub wave_format: u16,
    /// Number of interleaved audio channels.
    pub channel_count: u16,
    /// Sample rate in Hz.
    pub samples_per_sec: u32,
    /// Bit depth per sample.
    pub bits_per_sample: u16,
    /// Stream flags.
    pub flags: u16,
}

/// Parsed `.xmv` file header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmvHeader {
    /// Byte size of the next packet following the header/first packet.
    pub next_packet_size: u32,
    /// Byte size of the initial packet.
    pub this_packet_size: u32,
    /// Maximum packet size anywhere in the container.
    pub max_packet_size: u32,
    /// Container magic (`b"xobX"`).
    pub magic: [u8; 4],
    /// File type identifier (usually `1` for XMV).
    pub file_type: u32,
    /// Video frame width in pixels.
    pub width: u32,
    /// Video frame height in pixels.
    pub height: u32,
    /// Total movie duration in milliseconds.
    pub duration_ms: u32,
    /// Number of multiplexed audio streams.
    pub audio_stream_count: u32,
    /// Per-stream audio descriptors.
    pub audio_streams: Vec<XmvAudioStreamDesc>,
    /// Total header byte size (fixed prefix + audio descriptors).
    pub header_size: usize,
}

/// Parsed header at the beginning of a single `.xmv` packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmvPacketHeader {
    /// Byte size of the following packet (`0` marks the final packet).
    pub next_packet_size: u32,
    /// Byte length of the video payload slice within this packet.
    pub video_data_size: u32,
    /// Number of encoded video frames contained in this packet.
    pub frame_count: u8,
    /// Byte lengths of each audio stream payload slice within this packet.
    pub audio_data_sizes: Vec<u32>,
}

/// Demuxed `.xmv` packet referencing borrowed video and audio payload slices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmvPacket<'a> {
    /// Parsed packet header metadata.
    pub header: XmvPacketHeader,
    /// Raw video frame payload bytes for this packet.
    pub video_data: &'a [u8],
    /// Raw audio payload slices, one per declared audio stream.
    pub audio_data: Vec<&'a [u8]>,
}

/// Errors produced by [`XmvDemuxer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmvError {
    /// Input buffer ended before the full header could be parsed.
    TruncatedHeader,
    /// Header magic did not equal [`XMV_MAGIC`].
    InvalidMagic([u8; 4]),
    /// Packet header or payload exceeded the available slice bounds.
    TruncatedPacket,
    /// Declared packet size was smaller than its header or overflowed bounds.
    InvalidPacketSize,
}

/// Zero-copy pure-Rust `.xmv` packet demuxer.
#[derive(Clone, Debug)]
pub struct XmvDemuxer<'a> {
    data: &'a [u8],
    header: XmvHeader,
    cursor: usize,
    next_packet_size: u32,
    eof: bool,
}

impl<'a> XmvDemuxer<'a> {
    /// Parses an [`XmvHeader`] from the front of `data`.
    pub fn parse_header(data: &'a [u8]) -> Result<XmvHeader, XmvError> {
        if data.len() < XMV_HEADER_FIXED_SIZE {
            return Err(XmvError::TruncatedHeader);
        }

        let read_u32 = |off: usize| -> Result<u32, XmvError> {
            let bytes: [u8; 4] = data[off..off + 4]
                .try_into()
                .map_err(|_| XmvError::TruncatedHeader)?;
            Ok(u32::from_le_bytes(bytes))
        };
        let read_u16 = |off: usize| -> Result<u16, XmvError> {
            let bytes: [u8; 2] = data[off..off + 2]
                .try_into()
                .map_err(|_| XmvError::TruncatedHeader)?;
            Ok(u16::from_le_bytes(bytes))
        };

        let next_packet_size = read_u32(0)?;
        let this_packet_size = read_u32(4)?;
        let max_packet_size = read_u32(8)?;
        let magic: [u8; 4] = data[12..16]
            .try_into()
            .map_err(|_| XmvError::TruncatedHeader)?;
        if magic != XMV_MAGIC {
            return Err(XmvError::InvalidMagic(magic));
        }

        let file_type = read_u32(16)?;
        let width = read_u32(20)?;
        let height = read_u32(24)?;
        let duration_ms = read_u32(28)?;
        let audio_stream_count = read_u32(32)?;

        let audio_bytes = (audio_stream_count as usize)
            .checked_mul(XMV_AUDIO_DESC_SIZE)
            .ok_or(XmvError::TruncatedHeader)?;
        let header_size = XMV_HEADER_FIXED_SIZE
            .checked_add(audio_bytes)
            .ok_or(XmvError::TruncatedHeader)?;
        if data.len() < header_size {
            return Err(XmvError::TruncatedHeader);
        }

        let mut audio_streams = Vec::with_capacity(audio_stream_count as usize);
        let mut off = XMV_HEADER_FIXED_SIZE;
        for _ in 0..audio_stream_count {
            audio_streams.push(XmvAudioStreamDesc {
                wave_format: read_u16(off)?,
                channel_count: read_u16(off + 2)?,
                samples_per_sec: read_u32(off + 4)?,
                bits_per_sample: read_u16(off + 8)?,
                flags: read_u16(off + 10)?,
            });
            off += XMV_AUDIO_DESC_SIZE;
        }

        Ok(XmvHeader {
            next_packet_size,
            this_packet_size,
            max_packet_size,
            magic,
            file_type,
            width,
            height,
            duration_ms,
            audio_stream_count,
            audio_streams,
            header_size,
        })
    }

    /// Creates a new [`XmvDemuxer`] positioned at the first packet after the header.
    pub fn new(data: &'a [u8]) -> Result<Self, XmvError> {
        let header = Self::parse_header(data)?;
        let cursor = header.header_size;
        let next_packet_size = header.next_packet_size;
        let eof = next_packet_size == 0 && cursor >= data.len();
        Ok(Self {
            data,
            header,
            cursor,
            next_packet_size,
            eof,
        })
    }

    /// Returns a reference to the parsed file header.
    pub fn header(&self) -> &XmvHeader {
        &self.header
    }

    /// Returns `true` when no further packets remain in the stream.
    pub fn is_eof(&self) -> bool {
        self.eof
    }

    /// Reads and demuxes the next packet, returning borrowed video and audio slices.
    pub fn next_packet(&mut self) -> Result<Option<XmvPacket<'a>>, XmvError> {
        if self.eof || self.cursor >= self.data.len() {
            self.eof = true;
            return Ok(None);
        }

        let audio_count = self.header.audio_stream_count as usize;
        let pkt_header_size = 4usize
            .checked_add(4)
            .and_then(|n| n.checked_add(audio_count.checked_mul(4)?))
            .ok_or(XmvError::InvalidPacketSize)?;

        let pkt_start = self.cursor;
        let header_end = pkt_start
            .checked_add(pkt_header_size)
            .ok_or(XmvError::TruncatedPacket)?;
        if self.data.len() < header_end {
            return Err(XmvError::TruncatedPacket);
        }

        let read_u32 = |off: usize| -> Result<u32, XmvError> {
            let bytes: [u8; 4] = self.data[off..off + 4]
                .try_into()
                .map_err(|_| XmvError::TruncatedPacket)?;
            Ok(u32::from_le_bytes(bytes))
        };

        let next_pkt_size = read_u32(pkt_start)?;
        let video_word = read_u32(pkt_start + 4)?;
        let video_data_size = video_word & XMV_STREAM_SIZE_MASK;
        let frame_count = (video_word >> 24) as u8;

        let mut audio_data_sizes = Vec::with_capacity(audio_count);
        let mut off = pkt_start + 8;
        for _ in 0..audio_count {
            let audio_word = read_u32(off)?;
            audio_data_sizes.push(audio_word & XMV_STREAM_SIZE_MASK);
            off += 4;
        }

        let video_start = header_end;
        let video_end = video_start
            .checked_add(video_data_size as usize)
            .ok_or(XmvError::InvalidPacketSize)?;
        if self.data.len() < video_end {
            return Err(XmvError::TruncatedPacket);
        }
        let video_data = &self.data[video_start..video_end];

        let mut audio_data = Vec::with_capacity(audio_count);
        let mut payload_cursor = video_end;
        for &audio_size in &audio_data_sizes {
            let audio_end = payload_cursor
                .checked_add(audio_size as usize)
                .ok_or(XmvError::InvalidPacketSize)?;
            if self.data.len() < audio_end {
                return Err(XmvError::TruncatedPacket);
            }
            audio_data.push(&self.data[payload_cursor..audio_end]);
            payload_cursor = audio_end;
        }

        let declared_size = self.next_packet_size as usize;
        if declared_size > 0 {
            let consumed = payload_cursor - pkt_start;
            if declared_size < consumed {
                return Err(XmvError::InvalidPacketSize);
            }
            let pkt_end = pkt_start
                .checked_add(declared_size)
                .ok_or(XmvError::InvalidPacketSize)?;
            if self.data.len() < pkt_end {
                return Err(XmvError::TruncatedPacket);
            }
            self.cursor = pkt_end;
        } else {
            self.cursor = payload_cursor;
        }

        self.next_packet_size = next_pkt_size;
        if next_pkt_size == 0 || self.cursor >= self.data.len() {
            self.eof = true;
        }

        Ok(Some(XmvPacket {
            header: XmvPacketHeader {
                next_packet_size: next_pkt_size,
                video_data_size,
                frame_count,
                audio_data_sizes,
            },
            video_data,
            audio_data,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_packet(next_packet_size: u32, frame_count: u8, video: &[u8], audios: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&next_packet_size.to_le_bytes());
        let video_word = (video.len() as u32 & XMV_STREAM_SIZE_MASK) | ((frame_count as u32) << 24);
        out.extend_from_slice(&video_word.to_le_bytes());
        for a in audios {
            let audio_word = a.len() as u32 & XMV_STREAM_SIZE_MASK;
            out.extend_from_slice(&audio_word.to_le_bytes());
        }
        out.extend_from_slice(video);
        for a in audios {
            out.extend_from_slice(a);
        }
        out
    }

    #[test]
    fn demuxes_xmv_header_and_packet_streams() {
        let p2_video = b"VID2";
        let p2_audio = b"AUD2";
        let pkt2 = build_packet(0, 1, p2_video, &[p2_audio]);

        let p1_video = b"VIDEO_ONE";
        let p1_audio = b"AUDIO_ONE";
        let pkt1 = build_packet(pkt2.len() as u32, 2, p1_video, &[p1_audio]);

        let mut stream = Vec::new();
        stream.extend_from_slice(&(pkt1.len() as u32).to_le_bytes()); // next_packet_size
        stream.extend_from_slice(&0u32.to_le_bytes()); // this_packet_size
        stream.extend_from_slice(&(pkt1.len().max(pkt2.len()) as u32).to_le_bytes()); // max_packet_size
        stream.extend_from_slice(&XMV_MAGIC);
        stream.extend_from_slice(&1u32.to_le_bytes()); // file_type
        stream.extend_from_slice(&640u32.to_le_bytes()); // width
        stream.extend_from_slice(&480u32.to_le_bytes()); // height
        stream.extend_from_slice(&1000u32.to_le_bytes()); // duration_ms
        stream.extend_from_slice(&1u32.to_le_bytes()); // audio_stream_count

        // Audio descriptor (12 bytes): Xbox ADPCM, stereo, 44100 Hz, 4-bit.
        stream.extend_from_slice(&0x0069u16.to_le_bytes());
        stream.extend_from_slice(&2u16.to_le_bytes());
        stream.extend_from_slice(&44_100u32.to_le_bytes());
        stream.extend_from_slice(&4u16.to_le_bytes());
        stream.extend_from_slice(&0u16.to_le_bytes());

        stream.extend_from_slice(&pkt1);
        stream.extend_from_slice(&pkt2);

        let mut demuxer = XmvDemuxer::new(&stream).expect("valid XMV header");
        assert_eq!(demuxer.header().width, 640);
        assert_eq!(demuxer.header().height, 480);
        assert_eq!(demuxer.header().duration_ms, 1000);
        assert_eq!(demuxer.header().audio_stream_count, 1);
        assert_eq!(demuxer.header().audio_streams[0].samples_per_sec, 44_100);
        assert_eq!(demuxer.header().audio_streams[0].channel_count, 2);
        assert!(!demuxer.is_eof());

        let first = demuxer.next_packet().unwrap().expect("first packet");
        assert_eq!(first.header.frame_count, 2);
        assert_eq!(first.video_data, p1_video);
        assert_eq!(first.audio_data.as_slice(), &[p1_audio.as_slice()]);
        assert!(!demuxer.is_eof());

        let second = demuxer.next_packet().unwrap().expect("second packet");
        assert_eq!(second.header.frame_count, 1);
        assert_eq!(second.header.next_packet_size, 0);
        assert_eq!(second.video_data, p2_video);
        assert_eq!(second.audio_data.as_slice(), &[p2_audio.as_slice()]);
        assert!(demuxer.is_eof());

        assert_eq!(demuxer.next_packet().unwrap(), None);

        // Reject invalid magic cleanly.
        let mut bad = stream.clone();
        bad[12..16].copy_from_slice(b"BAD!");
        assert_eq!(
            XmvDemuxer::parse_header(&bad),
            Err(XmvError::InvalidMagic(*b"BAD!"))
        );
    }
}
