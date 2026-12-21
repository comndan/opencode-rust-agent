# OpenCode Rust Agent

مشروع جديد من الصفر بلغة Rust (واجهة Tauri على WebView ونواة Rust)، منفصل تماماً عن نسخة Kotlin الخفيفة (OpenCode Lite) التي تبقى كما هي وتعمل.

## المرحلة 1 — هيكل محلي قابل للتجربة

هذه المرحلة تثبت فقط أن تطبيق Rust يُبنى في GitHub Actions ويُثبّت بجانب Lite على نفس الهاتف:

- شاشة محادثة محلية: حقل نص وزر إرسال يضيف النص كرسالة محلية في الشاشة.
- بلا شبكة، بلا نماذج ذكاء، بلا ملفات، بلا أوامر shell، وبلا أي وصول root/su في هذه المرحلة.
- الحزمة `com.comndan.opcoderust` واسم التطبيق "OpenCode Rust"، مختلفان عن التطبيق الرسمي ونسخة Lite (`.native.light`)، فيثبّت بجانبهما.

## لماذا Tauri v2 في هذه المرحلة؟

لأنه المسار الأقصر الموثّق لبناء APK قابل للتثبيت في GitHub Actions اليوم (JDK 17 + Android SDK/NDK + Rust target ‏aarch64 + ‏`tauri android build --apk --target aarch64 --debug` مع توقيع debug التجريبي). بديل Slint نقيٌّ أكثر كـ Rust لكنه يحتاج NDK r30 أو بناء Skia من المصدر، وتوقيع cargo-apk التجريبي أقل تأكداً، فأُجّل إلى مرحلة لاحقة إن أردنا واجهة Rust خالصة.

## البناء

من تبويب Actions اختر Workflow ‏"Android build" ثم Run workflow — يُنتج Artifact باسم `opencode-rust-agent-android-arm64-debug` فيه الـ APK ‏(arm64-v8a, debug-signed). لا أسرار ولا keystore في المستودع.

## المراحل لاحقاً (غير موجودة في المرحلة 1)

نماذج OpenCode المجانية، ثم أدوات الملفات والأوامر، ثم بوابة الروت (مطفأة افتراضياً ولا تعمل إلا بإذن KernelSU + أمر/زر من المحادثة).
