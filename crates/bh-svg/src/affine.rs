//! 二维仿射变换矩阵（3×2 齐次矩阵标准实现）。
//!
//! 变换方程：
//! - `x' = m00 * x + m01 * y + m02`
//! - `y' = m10 * x + m11 * y + m12`

/// 角度转弧度。
pub fn to_radians(deg: f64) -> f64 {
    deg.to_radians()
}

/// 弧度转角度。
pub fn to_degrees(rad: f64) -> f64 {
    rad.to_degrees()
}

/// 二维仿射变换矩阵，按列主序存储六个元素 `(m00, m10, m01, m11, m02, m12)`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub m00: f64,
    pub m10: f64,
    pub m01: f64,
    pub m11: f64,
    pub m02: f64,
    pub m12: f64,
}

impl Default for Affine {
    fn default() -> Self {
        Self::identity()
    }
}

impl Affine {
    /// 单位变换矩阵。
    pub const fn identity() -> Self {
        Self {
            m00: 1.0,
            m10: 0.0,
            m01: 0.0,
            m11: 1.0,
            m02: 0.0,
            m12: 0.0,
        }
    }

    /// 构造平移矩阵。
    pub const fn translate_instance(tx: f64, ty: f64) -> Self {
        Self {
            m00: 1.0,
            m10: 0.0,
            m01: 0.0,
            m11: 1.0,
            m02: tx,
            m12: ty,
        }
    }

    /// 构造缩放矩阵。
    pub const fn scale_instance(sx: f64, sy: f64) -> Self {
        Self {
            m00: sx,
            m10: 0.0,
            m01: 0.0,
            m11: sy,
            m02: 0.0,
            m12: 0.0,
        }
    }

    /// 构造错切矩阵。
    pub const fn shear_instance(shx: f64, shy: f64) -> Self {
        Self {
            m00: 1.0,
            m10: shy,
            m01: shx,
            m11: 1.0,
            m02: 0.0,
            m12: 0.0,
        }
    }

    /// 构造绕原点旋转 `theta` 弧度的旋转矩阵。
    pub fn rotate_instance(theta: f64) -> Self {
        let (mut sin, mut cos) = theta.sin_cos();
        if sin == 1.0 || sin == -1.0 {
            cos = 0.0;
        } else if cos == 1.0 || cos == -1.0 {
            sin = 0.0;
        }
        Self {
            m00: cos,
            m10: sin,
            m01: -sin,
            m11: cos,
            m02: 0.0,
            m12: 0.0,
        }
    }

    /// 构造绕锚点 `(ax, ay)` 旋转 `theta` 弧度的变换矩阵。
    pub fn rotate_instance_about(theta: f64, ax: f64, ay: f64) -> Self {
        let r = Self::rotate_instance(theta);
        let one_minus_cos = 1.0 - r.m00;
        Self {
            m00: r.m00,
            m10: r.m10,
            m01: r.m01,
            m11: r.m11,
            m02: ax * one_minus_cos + ay * r.m10,
            m12: ay * one_minus_cos - ax * r.m10,
        }
    }

    /// 由扁平数组 `[m00, m10, m01, m11, m02, m12]` 构造仿射矩阵。
    pub fn from_flat(f: [f32; 6]) -> Self {
        Self {
            m00: f[0] as f64,
            m10: f[1] as f64,
            m01: f[2] as f64,
            m11: f[3] as f64,
            m02: f[4] as f64,
            m12: f[5] as f64,
        }
    }

    /// 是否为单位矩阵。
    pub fn is_identity(&self) -> bool {
        self.m00 == 1.0
            && self.m10 == 0.0
            && self.m01 == 0.0
            && self.m11 == 1.0
            && self.m02 == 0.0
            && self.m12 == 0.0
    }

    /// 右乘平移变换：`self = self * T(tx, ty)`。
    pub fn translate(&mut self, tx: f64, ty: f64) {
        self.m02 += self.m00 * tx + self.m01 * ty;
        self.m12 += self.m10 * tx + self.m11 * ty;
    }

    /// 右乘缩放变换：`self = self * S(sx, sy)`。
    pub fn scale(&mut self, sx: f64, sy: f64) {
        self.m00 *= sx;
        self.m10 *= sx;
        self.m01 *= sy;
        self.m11 *= sy;
    }

    /// 矩阵右乘：`self = self * rhs`（先施加 `rhs`，再施加当前变换）。
    pub fn concatenate(&mut self, rhs: &Affine) {
        let a = *self;
        self.m00 = a.m00 * rhs.m00 + a.m01 * rhs.m10;
        self.m01 = a.m00 * rhs.m01 + a.m01 * rhs.m11;
        self.m02 = a.m00 * rhs.m02 + a.m01 * rhs.m12 + a.m02;
        self.m10 = a.m10 * rhs.m00 + a.m11 * rhs.m10;
        self.m11 = a.m10 * rhs.m01 + a.m11 * rhs.m11;
        self.m12 = a.m10 * rhs.m02 + a.m11 * rhs.m12 + a.m12;
    }

    /// 矩阵左乘：`self = lhs * self`（先施加当前变换，再施加 `lhs`）。
    pub fn pre_concatenate(&mut self, lhs: &Affine) {
        let mut combined = *lhs;
        combined.concatenate(self);
        *self = combined;
    }

    /// 原地变换交错坐标数组 `[x0, y0, x1, y1, ...]`。
    pub fn transform_f32(&self, pts: &mut [f32]) {
        if self.is_identity() {
            return;
        }
        for pair in pts.as_chunks_mut::<2>().0 {
            let x = pair[0] as f64;
            let y = pair[1] as f64;
            pair[0] = (self.m00 * x + self.m01 * y + self.m02) as f32;
            pair[1] = (self.m10 * x + self.m11 * y + self.m12) as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_compose_and_transform() {
        let mut t = Affine::translate_instance(10.0, 20.0);
        t.concatenate(&Affine::scale_instance(2.0, 3.0));
        let mut pts = [1.0f32, 2.0, -3.0, 4.0];
        t.transform_f32(&mut pts);
        assert!((pts[0] - 12.0).abs() < 1e-5);
        assert!((pts[1] - 26.0).abs() < 1e-5);
        assert!((pts[2] - 4.0).abs() < 1e-5);
        assert!((pts[3] - 32.0).abs() < 1e-5);

        let rot = Affine::rotate_instance_about(std::f64::consts::FRAC_PI_2, 5.0, 5.0);
        let mut p = [10.0f32, 5.0];
        rot.transform_f32(&mut p);
        assert!((p[0] - 5.0).abs() < 1e-5);
        assert!((p[1] - 10.0).abs() < 1e-5);
    }
}
