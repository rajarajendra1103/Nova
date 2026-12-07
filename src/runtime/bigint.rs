use std::cmp::Ordering;
use std::fmt;

/// Zero-dependency arbitrary-precision signed integer for Nova's `big` type (base 10^9 limbs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BigInt {
    pub neg: bool,
    pub limbs: Vec<u32>, // little-endian base 1_000_000_000
}

const BASE: u64 = 1_000_000_000;

impl BigInt {
    pub fn zero() -> Self {
        Self {
            neg: false,
            limbs: Vec::new(),
        }
    }

    pub fn from_i64(n: i64) -> Self {
        if n == 0 {
            return Self::zero();
        }
        let neg = n < 0;
        let mut v = n.unsigned_abs();
        let mut limbs = Vec::new();
        while v > 0 {
            limbs.push((v % BASE) as u32);
            v /= BASE;
        }
        Self { neg, limbs }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("empty big integer string".to_string());
        }
        let (neg, digits) = if let Some(rest) = trimmed.strip_prefix('-') {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            (false, rest)
        } else {
            (false, trimmed)
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid big integer '{}'", s));
        }
        let digits = digits.trim_start_matches('0');
        if digits.is_empty() {
            return Ok(Self::zero());
        }
        let mut limbs = Vec::new();
        let mut end = digits.len();
        while end > 0 {
            let start = end.saturating_sub(9);
            let chunk: u32 = digits[start..end].parse().unwrap();
            limbs.push(chunk);
            end = start;
        }
        Ok(Self { neg, limbs }.normalized())
    }

    fn normalized(mut self) -> Self {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.neg = false;
        }
        self
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    pub fn abs(&self) -> Self {
        Self {
            neg: false,
            limbs: self.limbs.clone(),
        }
    }

    pub fn negate(&self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self {
                neg: !self.neg,
                limbs: self.limbs.clone(),
            }
        }
    }

    pub fn to_f64(&self) -> f64 {
        let mut acc = 0.0f64;
        for &limb in self.limbs.iter().rev() {
            acc = acc * (BASE as f64) + (limb as f64);
        }
        if self.neg {
            -acc
        } else {
            acc
        }
    }

    pub fn to_i64(&self) -> Option<i64> {
        self.to_string().parse::<i64>().ok()
    }

    fn cmp_abs(a: &[u32], b: &[u32]) -> Ordering {
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        for (&x, &y) in a.iter().rev().zip(b.iter().rev()) {
            if x != y {
                return x.cmp(&y);
            }
        }
        Ordering::Equal
    }

    fn add_abs(a: &[u32], b: &[u32]) -> Vec<u32> {
        let len = a.len().max(b.len());
        let mut out = Vec::with_capacity(len + 1);
        let mut carry = 0u64;
        for i in 0..len {
            let sum = a.get(i).copied().unwrap_or(0) as u64
                + b.get(i).copied().unwrap_or(0) as u64
                + carry;
            out.push((sum % BASE) as u32);
            carry = sum / BASE;
        }
        if carry > 0 {
            out.push(carry as u32);
        }
        out
    }

    // Assumes |a| >= |b|
    fn sub_abs(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i64;
        for (i, &limb) in a.iter().enumerate() {
            let av = limb as i64 - borrow;
            let bv = b.get(i).copied().unwrap_or(0) as i64;
            if av < bv {
                out.push((av + BASE as i64 - bv) as u32);
                borrow = 1;
            } else {
                out.push((av - bv) as u32);
                borrow = 0;
            }
        }
        out
    }

    pub fn add(&self, other: &Self) -> Self {
        if self.neg == other.neg {
            Self {
                neg: self.neg,
                limbs: Self::add_abs(&self.limbs, &other.limbs),
            }
            .normalized()
        } else {
            match Self::cmp_abs(&self.limbs, &other.limbs) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => Self {
                    neg: self.neg,
                    limbs: Self::sub_abs(&self.limbs, &other.limbs),
                }
                .normalized(),
                Ordering::Less => Self {
                    neg: other.neg,
                    limbs: Self::sub_abs(&other.limbs, &self.limbs),
                }
                .normalized(),
            }
        }
    }

    pub fn sub(&self, other: &Self) -> Self {
        self.add(&other.negate())
    }

    pub fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut res = vec![0u64; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.limbs.iter().enumerate() {
                let prod = (a as u64) * (b as u64) + res[i + j] + carry;
                res[i + j] = prod % BASE;
                carry = prod / BASE;
            }
            if carry > 0 {
                res[i + other.limbs.len()] += carry;
            }
        }
        let limbs: Vec<u32> = res.into_iter().map(|x| x as u32).collect();
        Self {
            neg: self.neg ^ other.neg,
            limbs,
        }
        .normalized()
    }

    fn mul_u32(&self, k: u32) -> Self {
        if k == 0 || self.is_zero() {
            return Self::zero();
        }
        let mut out = Vec::with_capacity(self.limbs.len() + 1);
        let mut carry = 0u64;
        for &limb in &self.limbs {
            let prod = (limb as u64) * (k as u64) + carry;
            out.push((prod % BASE) as u32);
            carry = prod / BASE;
        }
        if carry > 0 {
            out.push(carry as u32);
        }
        Self {
            neg: self.neg,
            limbs: out,
        }
        .normalized()
    }

    /// Truncating division and remainder on magnitudes: returns (quot, rem).
    fn div_rem_abs(a: &Self, b: &Self) -> Result<(Self, Self), String> {
        if b.is_zero() {
            return Err("division by zero".to_string());
        }
        let a_abs = a.abs();
        let b_abs = b.abs();
        if a_abs.cmp_val(&b_abs) == Ordering::Less {
            return Ok((Self::zero(), a_abs));
        }
        // Long division in base 10^9 using binary search per limb
        let mut q_limbs = vec![0u32; a_abs.limbs.len()];
        let mut rem = Self::zero();
        for i in (0..a_abs.limbs.len()).rev() {
            // rem = rem * BASE + a_abs.limbs[i]
            if !rem.is_zero() {
                rem.limbs.insert(0, a_abs.limbs[i]);
            } else if a_abs.limbs[i] != 0 {
                rem.limbs.push(a_abs.limbs[i]);
            }
            // Binary search digit in [0, BASE-1]
            let mut lo = 0u32;
            let mut hi = (BASE - 1) as u32;
            let mut best = 0u32;
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let prod = b_abs.mul_u32(mid);
                match prod.cmp_val(&rem) {
                    Ordering::Less | Ordering::Equal => {
                        best = mid;
                        lo = mid + 1;
                    }
                    Ordering::Greater => {
                        if mid == 0 {
                            break;
                        }
                        hi = mid - 1;
                    }
                }
            }
            q_limbs[i] = best;
            if best > 0 {
                rem = rem.sub(&b_abs.mul_u32(best));
            }
        }
        let q = Self {
            neg: false,
            limbs: q_limbs,
        }
        .normalized();
        Ok((q, rem.normalized()))
    }

    /// Floor division toward negative infinity and consistent modulus.
    pub fn floor_div_mod(&self, other: &Self) -> Result<(Self, Self), String> {
        let (mut q, r_abs) = Self::div_rem_abs(self, other)?;
        if q.is_zero() {
            q.neg = false;
        } else {
            q.neg = self.neg ^ other.neg;
        }
        let mut r = if r_abs.is_zero() {
            Self::zero()
        } else if self.neg {
            r_abs.negate()
        } else {
            r_abs
        };
        if !r.is_zero() && (self.neg ^ other.neg) {
            q = q.sub(&Self::from_i64(1));
            r = self.sub(&q.mul(other));
        }
        Ok((q.normalized(), r.normalized()))
    }

    pub fn pow_u32(&self, mut exp: u32) -> Self {
        let mut base = self.clone();
        let mut res = Self::from_i64(1);
        while exp > 0 {
            if exp & 1 == 1 {
                res = res.mul(&base);
            }
            exp >>= 1;
            if exp > 0 {
                base = base.mul(&base);
            }
        }
        res
    }

    pub fn cmp_val(&self, other: &Self) -> Ordering {
        if self.is_zero() && other.is_zero() {
            return Ordering::Equal;
        }
        match (self.neg, other.neg) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => Self::cmp_abs(&self.limbs, &other.limbs),
            (true, true) => Self::cmp_abs(&other.limbs, &self.limbs),
        }
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_val(other)
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return write!(f, "0");
        }
        if self.neg {
            write!(f, "-")?;
        }
        let mut first = true;
        for &limb in self.limbs.iter().rev() {
            if first {
                write!(f, "{}", limb)?;
                first = false;
            } else {
                write!(f, "{:09}", limb)?;
            }
        }
        Ok(())
    }
}
