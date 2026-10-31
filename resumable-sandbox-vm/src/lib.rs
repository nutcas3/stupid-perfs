#![no_std]

//! A bounded integer bytecode interpreter with versioned resumable state.

const STATE_MAGIC: [u8; 4] = *b"RVM2";
const STATE_HEADER: usize = 15;
const STATE_CHECKSUM_SIZE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    ProgramTooLarge,
    InvalidOpcode(u8),
    TruncatedInstruction,
    StackOverflow,
    StackUnderflow,
    ArithmeticOverflow,
    InvalidState,
    StateBufferTooSmall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Yielded,
    Halted,
}

pub struct Machine<'program, const STACK: usize> {
    program: &'program [u8],
    fingerprint: u32,
    pc: usize,
    stack: [i32; STACK],
    stack_len: usize,
    halted: bool,
}

impl<'program, const STACK: usize> Machine<'program, STACK> {
    pub fn new(program: &'program [u8]) -> Result<Self, Error> {
        if u32::try_from(program.len()).is_err() {
            return Err(Error::ProgramTooLarge);
        }
        Ok(Self {
            program,
            fingerprint: fingerprint(program),
            pc: 0,
            stack: [0; STACK],
            stack_len: 0,
            halted: false,
        })
    }

    /// Restores state for the same bytecode.
    ///
    /// State bytes must come from trusted storage. The checksum detects
    /// accidental corruption; it does not authenticate state against an
    /// attacker who can rewrite the checksum.
    pub fn restore(program: &'program [u8], state: &[u8]) -> Result<Self, Error> {
        if u32::try_from(program.len()).is_err()
            || state.len() < STATE_HEADER + STATE_CHECKSUM_SIZE
            || state[..4] != STATE_MAGIC
        {
            return Err(Error::InvalidState);
        }
        let expected_fingerprint = read_u32(state, 4);
        if expected_fingerprint != fingerprint(program) {
            return Err(Error::InvalidState);
        }
        let pc = read_u32(state, 8) as usize;
        let stack_len = read_u16(state, 12) as usize;
        let halted = match state[14] {
            0 => false,
            1 => true,
            _ => return Err(Error::InvalidState),
        };
        let state_data_len = STATE_HEADER
            .checked_add(stack_len.checked_mul(4).ok_or(Error::InvalidState)?)
            .ok_or(Error::InvalidState)?;
        let expected_len = state_data_len
            .checked_add(STATE_CHECKSUM_SIZE)
            .ok_or(Error::InvalidState)?;
        if state.len() != expected_len
            || stack_len > STACK
            || pc > program.len()
            || !valid_program_counter(program, pc, halted)
        {
            return Err(Error::InvalidState);
        }
        if read_u32(state, state_data_len) != checksum(&state[..state_data_len]) {
            return Err(Error::InvalidState);
        }

        let mut machine = Self::new(program)?;
        machine.pc = pc;
        machine.stack_len = stack_len;
        machine.halted = halted;
        for index in 0..stack_len {
            machine.stack[index] = read_i32(state, STATE_HEADER + index * 4);
        }
        Ok(machine)
    }

    /// Executes at most `instruction_budget` instructions.
    ///
    /// If an instruction traps, its program counter and stack are unchanged,
    /// so callers can inspect the error or retry after changing external state.
    pub fn run(&mut self, instruction_budget: usize) -> Result<RunStatus, Error> {
        if self.halted {
            return Ok(RunStatus::Halted);
        }
        for _ in 0..instruction_budget {
            let instruction_pc = self.pc;
            let instruction_stack_len = self.stack_len;
            match self.execute_instruction() {
                Ok(true) => return Ok(RunStatus::Halted),
                Ok(false) => {}
                Err(error) => {
                    self.pc = instruction_pc;
                    self.stack_len = instruction_stack_len;
                    return Err(error);
                }
            }
        }
        Ok(RunStatus::Yielded)
    }

    fn execute_instruction(&mut self) -> Result<bool, Error> {
        let opcode = self.fetch_byte()?;
        match opcode {
            0x00 => {
                self.halted = true;
                Ok(true)
            }
            0x01 => {
                let value = self.fetch_i32()?;
                self.push(value)?;
                Ok(false)
            }
            0x02 => {
                let rhs = self.pop()?;
                let lhs = self.pop()?;
                self.push(lhs.checked_add(rhs).ok_or(Error::ArithmeticOverflow)?)?;
                Ok(false)
            }
            0x03 => {
                let rhs = self.pop()?;
                let lhs = self.pop()?;
                self.push(lhs.checked_sub(rhs).ok_or(Error::ArithmeticOverflow)?)?;
                Ok(false)
            }
            0x04 => {
                let rhs = self.pop()?;
                let lhs = self.pop()?;
                self.push(lhs.checked_mul(rhs).ok_or(Error::ArithmeticOverflow)?)?;
                Ok(false)
            }
            0x05 => {
                let value = *self
                    .stack
                    .get(self.stack_len.checked_sub(1).ok_or(Error::StackUnderflow)?)
                    .ok_or(Error::StackUnderflow)?;
                self.push(value)?;
                Ok(false)
            }
            0x06 => {
                self.pop()?;
                Ok(false)
            }
            other => Err(Error::InvalidOpcode(other)),
        }
    }

    pub fn stack(&self) -> &[i32] {
        &self.stack[..self.stack_len]
    }

    pub fn program_counter(&self) -> usize {
        self.pc
    }

    /// Serializes execution state and a corruption-detection checksum.
    ///
    /// The checksum is not a MAC. Do not use this format to accept state from
    /// untrusted parties.
    pub fn serialize(&self, output: &mut [u8]) -> Result<usize, Error> {
        let state_data_len = STATE_HEADER + self.stack_len * 4;
        let required = state_data_len + STATE_CHECKSUM_SIZE;
        if output.len() < required {
            return Err(Error::StateBufferTooSmall);
        }
        output[..4].copy_from_slice(&STATE_MAGIC);
        write_u32(output, 4, self.fingerprint);
        write_u32(
            output,
            8,
            u32::try_from(self.pc).map_err(|_| Error::InvalidState)?,
        );
        write_u16(
            output,
            12,
            u16::try_from(self.stack_len).map_err(|_| Error::InvalidState)?,
        );
        output[14] = u8::from(self.halted);
        for (index, value) in self.stack().iter().enumerate() {
            write_i32(output, STATE_HEADER + index * 4, *value);
        }
        write_u32(output, state_data_len, checksum(&output[..state_data_len]));
        Ok(required)
    }

    fn fetch_byte(&mut self) -> Result<u8, Error> {
        let byte = *self
            .program
            .get(self.pc)
            .ok_or(Error::TruncatedInstruction)?;
        self.pc += 1;
        Ok(byte)
    }

    fn fetch_i32(&mut self) -> Result<i32, Error> {
        let end = self.pc.checked_add(4).ok_or(Error::TruncatedInstruction)?;
        let bytes = self
            .program
            .get(self.pc..end)
            .ok_or(Error::TruncatedInstruction)?;
        self.pc = end;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn push(&mut self, value: i32) -> Result<(), Error> {
        let slot = self
            .stack
            .get_mut(self.stack_len)
            .ok_or(Error::StackOverflow)?;
        *slot = value;
        self.stack_len += 1;
        Ok(())
    }

    fn pop(&mut self) -> Result<i32, Error> {
        self.stack_len = self.stack_len.checked_sub(1).ok_or(Error::StackUnderflow)?;
        Ok(self.stack[self.stack_len])
    }
}

fn valid_program_counter(program: &[u8], pc: usize, halted: bool) -> bool {
    let mut cursor = 0;
    let mut last_was_halt = false;
    while cursor < pc {
        let Some(&opcode) = program.get(cursor) else {
            return false;
        };
        let width = match opcode {
            0x00 | 0x02..=0x06 => 1,
            0x01 => 5,
            _ => return false,
        };
        let Some(next) = cursor.checked_add(width) else {
            return false;
        };
        if next > pc || next > program.len() {
            return false;
        }
        last_was_halt = opcode == 0x00;
        if last_was_halt && next != pc {
            return false;
        }
        cursor = next;
    }
    cursor == pc && last_was_halt == halted
}

fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn fingerprint(bytes: &[u8]) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for byte in bytes {
        hash = (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193);
    }
    hash
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_i32(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_i32(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_program() -> [u8; 17] {
        let mut program = [0u8; 17];
        program[0] = 0x01;
        program[1..5].copy_from_slice(&40i32.to_le_bytes());
        program[5] = 0x01;
        program[6..10].copy_from_slice(&2i32.to_le_bytes());
        program[10] = 0x02;
        program[11] = 0x01;
        program[12..16].copy_from_slice(&3i32.to_le_bytes());
        program[16] = 0x04;
        // The test appends HALT separately so the instruction boundary is clear.
        program
    }

    #[test]
    fn execution_can_be_serialized_and_resumed() {
        let mut program = [0u8; 18];
        program[..17].copy_from_slice(&sample_program());
        program[17] = 0x00;

        let mut uninterrupted = Machine::<8>::new(&program).unwrap();
        assert_eq!(uninterrupted.run(16).unwrap(), RunStatus::Halted);
        assert_eq!(uninterrupted.stack(), &[126]);

        let mut paused = Machine::<8>::new(&program).unwrap();
        assert_eq!(paused.run(2).unwrap(), RunStatus::Yielded);
        let mut state = [0u8; STATE_HEADER + 8 * 4];
        let state_len = paused.serialize(&mut state).unwrap();
        let mut restored = Machine::<8>::restore(&program, &state[..state_len]).unwrap();
        assert_eq!(restored.run(16).unwrap(), RunStatus::Halted);
        assert_eq!(restored.stack(), uninterrupted.stack());
    }

    #[test]
    fn reports_invalid_program_and_stack_operations() {
        let mut invalid = Machine::<2>::new(&[0xFF]).unwrap();
        assert_eq!(invalid.run(1), Err(Error::InvalidOpcode(0xFF)));
        assert_eq!(invalid.program_counter(), 0);

        let mut underflow = Machine::<2>::new(&[0x02]).unwrap();
        assert_eq!(underflow.run(1), Err(Error::StackUnderflow));

        let mut overflow = Machine::<1>::new(&[0x01, 1, 0, 0, 0, 0x01, 2, 0, 0, 0]).unwrap();
        assert_eq!(overflow.run(2), Err(Error::StackOverflow));
    }

    #[test]
    fn failed_instructions_leave_pc_and_stack_unchanged() {
        let mut underflow = Machine::<2>::new(&[0x01, 1, 0, 0, 0, 0x02]).unwrap();
        assert_eq!(underflow.run(1), Ok(RunStatus::Yielded));
        let pc = underflow.program_counter();
        let mut stack = [0; 2];
        stack[..underflow.stack().len()].copy_from_slice(underflow.stack());
        assert_eq!(underflow.run(1), Err(Error::StackUnderflow));
        assert_eq!(underflow.program_counter(), pc);
        assert_eq!(underflow.stack(), &stack[..1]);

        let mut overflow =
            Machine::<2>::new(&[0x01, 0xff, 0xff, 0xff, 0x7f, 0x01, 1, 0, 0, 0, 0x02]).unwrap();
        assert_eq!(overflow.run(2), Ok(RunStatus::Yielded));
        let pc = overflow.program_counter();
        let mut stack = [0; 2];
        stack.copy_from_slice(overflow.stack());
        assert_eq!(overflow.run(1), Err(Error::ArithmeticOverflow));
        assert_eq!(overflow.program_counter(), pc);
        assert_eq!(overflow.stack(), &stack);

        let mut truncated = Machine::<1>::new(&[0x01, 1, 0]).unwrap();
        assert_eq!(truncated.run(1), Err(Error::TruncatedInstruction));
        assert_eq!(truncated.program_counter(), 0);
    }

    #[test]
    fn restore_rejects_corrupted_state_and_non_boundary_pc() {
        let program = [0x01, 42, 0, 0, 0, 0x00];
        let fresh = Machine::<2>::new(&program).unwrap();
        let mut running = Machine::<2>::new(&program).unwrap();
        assert_eq!(running.run(1), Ok(RunStatus::Yielded));
        let mut state = [0u8; STATE_HEADER + 2 * 4 + STATE_CHECKSUM_SIZE];
        let state_len = running.serialize(&mut state).unwrap();

        let mut corrupted = state;
        corrupted[STATE_HEADER] ^= 0x80;
        assert!(matches!(
            Machine::<2>::restore(&program, &corrupted[..state_len]),
            Err(Error::InvalidState)
        ));

        let mut interior_pc = state;
        write_u32(&mut interior_pc, 8, 2);
        let checksum_offset = state_len - STATE_CHECKSUM_SIZE;
        let tag = checksum(&interior_pc[..checksum_offset]);
        write_u32(&mut interior_pc, checksum_offset, tag);
        assert!(matches!(
            Machine::<2>::restore(&program, &interior_pc[..state_len]),
            Err(Error::InvalidState)
        ));

        let mut pristine = [0u8; STATE_HEADER + 2 * 4 + STATE_CHECKSUM_SIZE];
        let state_len = fresh.serialize(&mut pristine).unwrap();
        assert!(Machine::<2>::restore(&program, &pristine[..state_len]).is_ok());
    }

    #[test]
    fn rejects_state_for_a_different_program() {
        let machine = Machine::<2>::new(&[0x00]).unwrap();
        let mut bytes = [0u8; STATE_HEADER + STATE_CHECKSUM_SIZE];
        let len = machine.serialize(&mut bytes).unwrap();
        assert!(matches!(
            Machine::<2>::restore(&[0x01], &bytes[..len]),
            Err(Error::InvalidState)
        ));
    }
}
