import { existsSync } from 'node:fs';
import { Device } from './device';

/** Installs the build under test (ANDROID_APK) on the emulator ANDROID_SERIAL names. */
export default async function globalSetup(): Promise<void> {
  const apk = process.env.ANDROID_APK ?? '../../target/android/cloud-booth-debug.apk';
  const device = new Device(process.env.ANDROID_SERIAL ?? '');
  if (!existsSync(apk)) throw new Error(`no APK at ${apk}: run crates/app/build-android.sh, or set ANDROID_APK`);
  await device.adb('install', '-r', '-g', apk);
}
