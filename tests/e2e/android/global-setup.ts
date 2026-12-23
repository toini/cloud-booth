import { existsSync } from 'node:fs';
import { CAR_APP } from './car';
import { APP, Device } from './device';

/** Installs the build under test (ANDROID_APK) on the emulator ANDROID_SERIAL names. */
export default async function globalSetup(): Promise<void> {
  const apk = process.env.ANDROID_APK ?? '../../target/android/cloud-booth-debug.apk';
  const device = new Device(process.env.ANDROID_SERIAL ?? '');
  if (!existsSync(apk)) throw new Error(`no APK at ${apk}: run crates/app/build-android.sh, or set ANDROID_APK`);
  const app = process.env.ANDROID_DEVICE === 'car' ? CAR_APP : APP;
  // Each machine signs debug builds with a key of its own, and Android refuses an update signed with another.
  await device.adb('uninstall', app).catch(() => {});
  await device.adb('install', '-g', apk);
}
