//! The generator of the module `random`: the Mersenne Twister of Python.
//!
//! After the same seed it gives the same numbers as Python 3.12. Everything built on top of it
//! (`choice`, `sample`, and the distributions) is written in `random.rspy`.

use std::any::Any;

use num_bigint::{BigInt, BigUint};
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};

use crate::builtins::{natives, option};
use crate::crypto::{Algorithm, Hasher};
use crate::error::{Result, raise, type_error, value_error};
use crate::http::{Opaque, opaque, with_opaque};
use crate::number::Number;
use crate::value::{BuiltinType, Native, Value};

const SIZE: usize = 624;
const MIDDLE: usize = 397;
const UPPER: u32 = 0x8000_0000;
const LOWER: u32 = 0x7fff_ffff;
/// Largest number of bits that `getrandbits` makes at once.
const MAX_BITS: u64 = 1 << 32;

/// Where random 32-bit words come from.
pub trait Source {
    /// Returns the next word.
    fn word(&mut self) -> Result<u32>;
}

/// The random source of the operating system.
pub struct System;

impl Source for System {
    fn word(&mut self) -> Result<u32> {
        let mut bytes = [0; 4];
        fill(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }
}

/// Fills a buffer from the operating system. It never falls back to a weaker source.
pub fn fill(buffer: &mut [u8]) -> Result<()> {
    aws_lc_rs::rand::fill(buffer)
        .map_err(|_| raise("OSError", "cannot read the system random source"))
}

/// State of the Mersenne Twister.
#[derive(Debug)]
pub struct Twister {
    words: [u32; SIZE],
    next: usize,
}

impl Source for Twister {
    fn word(&mut self) -> Result<u32> {
        Ok(self.generate())
    }
}

impl Opaque for Twister {
    fn kind(&self) -> BuiltinType {
        BuiltinType::Random
    }

    fn methods(&self) -> &'static [Native] {
        METHODS
    }

    fn field(&self, _: &str) -> Option<Value> {
        None
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

impl Twister {
    /// Creates a generator that still has to be seeded.
    fn blank() -> Self {
        let mut twister = Self {
            words: [0; SIZE],
            next: SIZE,
        };
        twister.init_genrand(19_650_218);
        twister
    }

    fn init_genrand(&mut self, seed: u32) {
        self.words[0] = seed;
        for index in 1..SIZE {
            let previous = self.words[index - 1];
            self.words[index] = 1_812_433_253u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(index as u32);
        }
        self.next = SIZE;
    }

    /// Sets the state from a key, as `init_by_array` of the reference code.
    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19_650_218);
        let (mut i, mut j) = (1, 0);
        for _ in 0..SIZE.max(key.len()) {
            let previous = self.words[i - 1];
            self.words[i] = (self.words[i] ^ (previous ^ (previous >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= SIZE {
                self.words[0] = self.words[SIZE - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..SIZE - 1 {
            let previous = self.words[i - 1];
            self.words[i] = (self.words[i]
                ^ (previous ^ (previous >> 30)).wrapping_mul(1_566_083_941))
            .wrapping_sub(i as u32);
            i += 1;
            if i >= SIZE {
                self.words[0] = self.words[SIZE - 1];
                i = 1;
            }
        }
        self.words[0] = UPPER;
        self.next = SIZE;
    }

    /// Creates a generator seeded from the operating system.
    fn from_system() -> Result<Self> {
        let mut twister = Self::blank();
        twister.seed_system()?;
        Ok(twister)
    }

    fn seed_system(&mut self) -> Result<()> {
        let mut bytes = [0; SIZE * 4];
        fill(&mut bytes)?;
        let mut key = [0u32; SIZE];
        for (word, chunk) in key.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*chunk);
        }
        self.init_by_array(&key);
        Ok(())
    }

    fn refill(&mut self) {
        let step = |words: &[u32; SIZE], i: usize, j: usize, k: usize| {
            let y = (words[i] & UPPER) | (words[j] & LOWER);
            words[k] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { 0x9908_b0df }
        };
        for i in 0..SIZE - MIDDLE {
            self.words[i] = step(&self.words, i, i + 1, i + MIDDLE);
        }
        for i in SIZE - MIDDLE..SIZE - 1 {
            self.words[i] = step(&self.words, i, i + 1, i + MIDDLE - SIZE);
        }
        self.words[SIZE - 1] = step(&self.words, SIZE - 1, 0, MIDDLE - 1);
        self.next = 0;
    }

    fn generate(&mut self) -> u32 {
        if self.next >= SIZE {
            self.refill();
        }
        let mut y = self.words[self.next];
        self.next += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// Returns a float in `[0, 1)` with 53 random bits.
    fn float(&mut self) -> f64 {
        let a = self.generate() >> 5;
        let b = self.generate() >> 6;
        f64::from(a).mul_add(67_108_864.0, f64::from(b)) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// Seeds like `random.seed(a)` with version 2.
    fn seed(&mut self, seed: Option<&Value>) -> Result<()> {
        let Some(seed) = seed else {
            return self.seed_system();
        };
        let number = match seed {
            Value::Str(text) => with_digest(text.as_bytes()),
            Value::Bytes(bytes) => with_digest(bytes),
            // The hash of a float is the seed, as a 64-bit unsigned number.
            Value::Float(float) => BigUint::from(float_hash(*float).cast_unsigned()),
            other => match other.number() {
                Some(Number::Int(int)) => BigUint::from(int.unsigned_abs()),
                Some(Number::Big(big)) => big.magnitude().clone(),
                _ => {
                    return Err(type_error(
                        "The only supported seed types are: None,\nint, float, str, bytes, and bytearray.",
                    ));
                }
            },
        };
        let mut key = number.to_u32_digits();
        if key.is_empty() {
            key.push(0);
        }
        self.init_by_array(&key);
        Ok(())
    }
}

/// Reads the bytes followed by their SHA-512 digest as one big-endian number.
fn with_digest(bytes: &[u8]) -> BigUint {
    let digest = Hasher::new(Algorithm::Sha512).chain(bytes).finish();
    let mut all = bytes.to_vec();
    all.extend_from_slice(&digest);
    BigUint::from_bytes_be(&all)
}

/// Hash of a float, the same as in Python. It is a seed, so only equal results matter.
fn float_hash(float: f64) -> i64 {
    const P: u64 = (1 << 61) - 1;
    if float.is_nan() {
        return 0;
    }
    if float.is_infinite() {
        return if float > 0.0 { 314_159 } else { -314_159 };
    }
    let (mut fraction, mut exponent) = frexp(float.abs());
    let mut x: u64 = 0;
    loop {
        if fraction <= 0.0 {
            break;
        }
        x = ((x << 28) & P) | (x >> (61 - 28));
        fraction *= 268_435_456.0;
        exponent -= 28;
        // The integer part of a fraction below 2^28.
        let y = fraction as u64;
        fraction -= y as f64;
        x += y;
        if x >= P {
            x -= P;
        }
    }
    let shift = u32::try_from(exponent.rem_euclid(61)).unwrap_or(0);
    x = ((x << shift) & P) | (x >> (61 - shift));
    let hash = i64::try_from(x).unwrap_or(0);
    let hash = if float < 0.0 { -hash } else { hash };
    if hash == -1 { -2 } else { hash }
}

/// Splits a finite positive float into a fraction in `[0.5, 1)` and a power of two.
fn frexp(float: f64) -> (f64, i32) {
    if float == 0.0 {
        return (0.0, 0);
    }
    let (float, adjust) = if float < f64::MIN_POSITIVE {
        (float * 2f64.powi(54), -54)
    } else {
        (float, 0)
    };
    let bits = float.to_bits();
    let exponent = i32::try_from((bits >> 52) & 0x7ff).unwrap_or(0) - 1022 + adjust;
    let fraction = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
    (fraction, exponent)
}

// Random integers ------------------------------------------------------------------------------

/// Returns `bits` random bits, `1 <= bits <= 64`.
fn small_bits(source: &mut impl Source, bits: u32) -> Result<u64> {
    if bits <= 32 {
        return Ok(u64::from(source.word()? >> (32 - bits)));
    }
    let low = u64::from(source.word()?);
    let high = u64::from(source.word()? >> (64 - bits));
    Ok(low | high << 32)
}

/// Returns `bits` random bits as a big number. Words go from the least significant one.
fn big_bits(source: &mut impl Source, bits: u64) -> Result<BigUint> {
    let mut words = Vec::new();
    let mut left = bits;
    while left > 0 {
        let word = source.word()?;
        words.push(if left < 32 { word >> (32 - left) } else { word });
        left = left.saturating_sub(32);
    }
    Ok(BigUint::new(words))
}

fn random_bits(source: &mut impl Source, bits: u64) -> Result {
    match bits {
        0 => Ok(Value::Int(0)),
        1..=64 => {
            let bits = small_bits(source, u32::try_from(bits).unwrap_or(64))?;
            Ok(i64::try_from(bits).map_or_else(|_| Value::big(BigInt::from(bits)), Value::Int))
        }
        _ if bits > MAX_BITS => Err(raise("OverflowError", "too many random bits")),
        _ => Ok(Value::big(BigInt::from(big_bits(source, bits)?))),
    }
}

/// Returns a random number in `[0, n)` for `n > 0`, without bias.
fn below_u64(source: &mut impl Source, n: u64) -> Result<u64> {
    let bits = 64 - n.leading_zeros();
    loop {
        let r = small_bits(source, bits)?;
        if r < n {
            return Ok(r);
        }
    }
}

fn below_big(source: &mut impl Source, n: &BigUint) -> Result<BigUint> {
    let bits = n.bits();
    loop {
        let r = big_bits(source, bits)?;
        if r < *n {
            return Ok(r);
        }
    }
}

/// Returns a random number in `[0, n)`.
fn below(source: &mut impl Source, n: &BigUint) -> Result<BigUint> {
    match n.to_u64() {
        Some(n) => below_u64(source, n).map(BigUint::from),
        None => below_big(source, n),
    }
}

/// `randbelow` for any source: `n` must be positive.
pub fn below_value(source: &mut impl Source, n: &Number<'_>, message: &str) -> Result {
    if let Number::Int(n) = *n
        && n > 0
    {
        let result = below_u64(source, n.unsigned_abs())?;
        return Ok(Value::Int(i64::try_from(result).unwrap_or(i64::MAX)));
    }
    let n = to_big(n);
    let Some(n) = n.to_biguint().filter(|n| !n.is_zero()) else {
        return Err(value_error(message));
    };
    below_big(source, &n).map(|result| Value::big(BigInt::from(result)))
}

/// Reads an integer argument, as `operator.index`.
pub fn index(value: &Value) -> Result<Number<'_>> {
    match value.number() {
        Some(number @ (Number::Int(_) | Number::Big(_))) => Ok(number),
        _ => Err(type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value.type_name()
        ))),
    }
}

/// Reads an integer argument that must fit 64 bits.
pub fn small_index(value: &Value) -> Result<i64> {
    match index(value)? {
        Number::Int(int) => Ok(int),
        _ => Err(raise(
            "OverflowError",
            "Python int too large to convert to C long",
        )),
    }
}

fn to_big(number: &Number<'_>) -> BigInt {
    match number {
        Number::Int(int) => BigInt::from(*int),
        Number::Big(big) => big.as_ref().clone(),
        Number::Float(_) => BigInt::zero(),
    }
}

/// The size of `range(start, stop, step)`, or the error text of `randrange`.
fn range_size(start: &BigInt, stop: &BigInt, step: &BigInt) -> std::result::Result<BigInt, String> {
    let width = stop - start;
    let size = if *step == BigInt::from(1) {
        if !width.is_positive() {
            return Err(format!("empty range in randrange({start}, {stop})"));
        }
        width
    } else if step.is_positive() {
        Integer::div_floor(&(width + step - 1), step)
    } else if step.is_negative() {
        Integer::div_floor(&(width + step + 1), step)
    } else {
        return Err("zero step for randrange()".to_string());
    };
    if size.is_positive() {
        Ok(size)
    } else {
        Err(format!("empty range in randrange({start}, {stop}, {step})"))
    }
}

fn random_range(
    source: &mut impl Source,
    start: &Value,
    stop: Option<&Value>,
    step: &Value,
) -> Result {
    let start = index(start)?;
    let Some(stop) = stop else {
        // A step needs a stop, even a step that equals one.
        if !matches!(step, Value::Int(1)) {
            return Err(type_error("Missing a non-None stop argument"));
        }
        return below_value(source, &start, "empty range for randrange()");
    };
    let (stop, step) = (index(stop)?, index(step)?);
    if let (Number::Int(start), Number::Int(stop), Number::Int(step)) = (&start, &stop, &step)
        && let Some(result) = small_range(source, *start, *stop, *step)?
    {
        return Ok(result);
    }
    let (start, stop, step) = (to_big(&start), to_big(&stop), to_big(&step));
    let size = range_size(&start, &stop, &step).map_err(value_error)?;
    let size = size.magnitude();
    let picked = BigInt::from(below(source, size)?);
    Ok(Value::big(start + step * picked))
}

/// `randrange` on numbers that fit 64 bits. Returns `None` when the result may not.
fn small_range(
    source: &mut impl Source,
    start: i64,
    stop: i64,
    step: i64,
) -> Result<Option<Value>> {
    let (start, stop, step) = (i128::from(start), i128::from(stop), i128::from(step));
    let width = stop - start;
    let size = match step {
        1.. => Integer::div_floor(&(width + step - 1), &step),
        0 => return Err(value_error("zero step for randrange()")),
        _ => Integer::div_floor(&(width + step + 1), &step),
    };
    let Ok(size) = u64::try_from(size) else {
        return if size > 0 {
            Ok(None)
        } else if step == 1 {
            Err(value_error(format!(
                "empty range in randrange({start}, {stop})"
            )))
        } else {
            Err(value_error(format!(
                "empty range in randrange({start}, {stop}, {step})"
            )))
        };
    };
    if size == 0 {
        return Err(value_error(if step == 1 {
            format!("empty range in randrange({start}, {stop})")
        } else {
            format!("empty range in randrange({start}, {stop}, {step})")
        }));
    }
    let picked = i128::from(below_u64(source, size)?);
    Ok(Some(i64::try_from(start + step * picked).map_or_else(
        |_| Value::big(BigInt::from(start + step * picked)),
        Value::Int,
    )))
}

// Natives --------------------------------------------------------------------------------------

fn this<R>(args: &[Value], function: impl FnOnce(&mut Twister) -> Result<R>) -> Result<R> {
    with_opaque(&args[0], function)
        .unwrap_or_else(|| Err(type_error("expected a random generator")))
}

/// The methods of a generator.
static METHODS: &[Native] = natives! {
    "_randbelow"("self", "n") 2 |_, args| {
        this(args, |twister| {
            below_value(twister, &index(&args[1])?, "Upper bound must be positive.")
        })
    };
    "getrandbits"("self", "k") 2 |_, args| {
        let bits = small_index(&args[1])?;
        let bits = u64::try_from(bits)
            .map_err(|_| value_error("number of bits must be non-negative"))?;
        this(args, |twister| random_bits(twister, bits))
    };
    "randbytes"("self", "n") 2 |_, args| {
        let count = small_index(&args[1])?;
        let count = usize::try_from(count)
            .map_err(|_| value_error("number of bits must be non-negative"))?;
        if count > (MAX_BITS / 8) as usize {
            return Err(raise("OverflowError", "too many random bytes"));
        }
        this(args, |twister| {
            let mut out = Vec::with_capacity(count);
            while out.len() < count {
                let take = (count - out.len()).min(4);
                // As `getrandbits(8 * count)`: a partial last word keeps its high bits.
                let word = twister.generate() >> (32 - 8 * take);
                out.extend_from_slice(&word.to_le_bytes()[..take]);
            }
            Ok(crate::bytes::value(out))
        })
    };
    "randint"("self", "a", "b") 3 |_, args| {
        let end = match index(&args[2])? {
            Number::Int(last) if last < i64::MAX => Value::Int(last + 1),
            last => Value::big(to_big(&last) + 1),
        };
        this(args, |twister| random_range(twister, &args[1], Some(&end), &Value::Int(1)))
    };
    "randrange"("self", "start", "stop", "step") 2 |_, args| {
        let step = option(args, 3).unwrap_or(&Value::Int(1));
        this(args, |twister| random_range(twister, &args[1], option(args, 2), step))
    };
    "random"("self") 1 |_, args| this(args, |twister| Ok(Value::Float(twister.float())));
    "seed"("self", "a") 1 |_, args| {
        this(args, |twister| twister.seed(option(args, 1)))?;
        Ok(Value::None)
    };
    "getstate"("self") 1 |_, args| {
        this(args, |twister| {
            let mut state: Vec<Value> = twister.words.iter().map(|word| Value::Int(i64::from(*word))).collect();
            state.push(Value::len(twister.next));
            Ok(Value::tuple(state))
        })
    };
    "setstate"("self", "state") 2 |_, args| {
        let items = match &args[1] {
            Value::Tuple(items) => items.to_vec(),
            Value::List(items) => items.borrow().clone(),
            _ => return Err(type_error("state vector must be a tuple")),
        };
        if items.len() != SIZE + 1 {
            return Err(value_error("state vector is the wrong size"));
        }
        let mut words = [0u32; SIZE];
        for (word, item) in words.iter_mut().zip(&items) {
            *word = u32::try_from(small_index(item)?)
                .map_err(|_| raise("OverflowError", "state vector item is out of range"))?;
        }
        let next = usize::try_from(small_index(&items[SIZE])?)
            .ok()
            .filter(|next| *next <= SIZE)
            .ok_or_else(|| value_error("invalid state"))?;
        this(args, |twister| {
            twister.words = words;
            twister.next = next;
            Ok(Value::None)
        })
    };
};

/// Functions of the module `_random`.
pub static FUNCTIONS: &[Native] = natives! {
    "new"() 0 |_, _| Ok(opaque(Twister::from_system()?));
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_reference_output_of_the_algorithm() {
        let mut twister = Twister::blank();
        twister.init_by_array(&[0x123, 0x234, 0x345, 0x456]);
        assert_eq!(twister.generate(), 1_067_595_299);
        assert_eq!(twister.generate(), 955_945_823);
    }

    #[test]
    fn hashes_floats_like_cpython() {
        assert_eq!(float_hash(1.5), 1_152_921_504_606_846_977);
        assert_eq!(float_hash(-2.25), -576_460_752_303_423_490);
        assert_eq!(float_hash(0.0), 0);
    }

    #[test]
    fn a_range_of_one_number_is_that_number() {
        let mut twister = Twister::blank();
        let result = small_range(&mut twister, 5, 6, 1).ok().flatten();
        assert!(matches!(result, Some(Value::Int(5))));
    }
}
