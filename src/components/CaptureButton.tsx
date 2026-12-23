import React, { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { Animated, Pressable, StyleSheet, View } from 'react-native';
import type { Camera } from 'react-native-vision-camera';
import type { MediaType } from '../domain/viewer';
import { createTestCapture, discardCapture, prewarmAudio } from '../state/media';
import { useTheme } from '../theme';
import { toPath } from '../utils/files';
import { logError } from '../utils/log';

/** Holding the shutter longer than this records video instead of taking a photo. */
const HOLD_TO_RECORD_MS = 220;

export interface CaptureButtonProps {
  cameraRef: RefObject<Camera | null>;
  flash: 'off' | 'on';
  simulator: boolean;
  onCapture: (path: string, mediaType: MediaType) => void;
}

export function CaptureButton({ cameraRef, flash, simulator, onCapture }: CaptureButtonProps) {
  const { colors } = useTheme();
  const [recording, setRecording] = useState(false);

  const holdTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const didRecord = useRef(false);
  const recordingCamera = useRef<Camera | null>(null);
  const mounted = useRef(true);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (holdTimer.current) {
        clearTimeout(holdTimer.current);
        holdTimer.current = null;
      }
      const activeCamera = recordingCamera.current;
      if (activeCamera) {
        recordingCamera.current = null;
        didRecord.current = false;
        activeCamera.stopRecording().catch(e => logError('stopRecording.unmount', e));
      }
    };
  }, []);

  // Native-driven so the press shows while the capture is still running.
  const shutterScale = useRef(new Animated.Value(1)).current;
  const animateShutter = useCallback(
    (to: number) => {
      Animated.spring(shutterScale, {
        toValue: to,
        useNativeDriver: true,
        speed: 40,
        bounciness: 6,
      }).start();
    },
    [shutterScale],
  );

  const takePhoto = useCallback(async () => {
    if (!cameraRef.current) return;
    try {
      const photo = await cameraRef.current.takePhoto({ flash });
      onCapture(toPath(photo.path), 'photo');
    } catch (e) {
      logError('takePhoto', e);
    }
  }, [cameraRef, flash, onCapture]);

  const startRecording = useCallback(() => {
    const activeCamera = cameraRef.current;
    if (!activeCamera || !mounted.current) return;
    recordingCamera.current = activeCamera;
    setRecording(true);
    activeCamera.startRecording({
      // iOS defaults to HEVC, which Android does not reliably decode.
      videoCodec: 'h264',
      onRecordingFinished: video => {
        recordingCamera.current = null;
        prewarmAudio();
        if (!mounted.current) {
          discardCapture(toPath(video.path));
          return;
        }
        setRecording(false);
        onCapture(toPath(video.path), 'video');
      },
      onRecordingError: e => {
        recordingCamera.current = null;
        prewarmAudio();
        if (mounted.current) setRecording(false);
        logError('record', e);
      },
    });
  }, [cameraRef, onCapture]);

  const stopRecording = useCallback(async () => {
    try {
      await (recordingCamera.current ?? cameraRef.current)?.stopRecording();
    } catch (e) {
      logError('stopRecording', e);
    }
  }, [cameraRef]);

  // Emulators without a camera get a synthesized JPEG.
  const takeTestPhoto = useCallback(async () => {
    try {
      const path = await createTestCapture();
      onCapture(path, 'photo');
    } catch (e) {
      logError('takeTestPhoto', e);
    }
  }, [onCapture]);

  const onShutterPressIn = () => {
    animateShutter(0.88);
    didRecord.current = false;
    if (holdTimer.current) clearTimeout(holdTimer.current);
    holdTimer.current = setTimeout(() => {
      holdTimer.current = null;
      didRecord.current = true;
      startRecording();
    }, HOLD_TO_RECORD_MS);
  };

  const onShutterPressOut = () => {
    animateShutter(1);
    if (holdTimer.current) {
      clearTimeout(holdTimer.current);
      holdTimer.current = null;
    }
    if (didRecord.current) stopRecording();
    else takePhoto();
  };

  return (
    <Animated.View style={{ transform: [{ scale: shutterScale }] }}>
      <Pressable
        onPressIn={simulator ? () => animateShutter(0.88) : onShutterPressIn}
        onPressOut={
          simulator
            ? () => {
                animateShutter(1);
                takeTestPhoto();
              }
            : onShutterPressOut
        }
        style={[styles.captureBtn, recording && { borderColor: colors.error }]}
        accessibilityLabel="Capture"
      >
        <View
          style={[
            styles.captureBtnInner,
            recording && [styles.captureBtnInnerActive, { backgroundColor: colors.error }],
          ]}
        />
      </Pressable>
    </Animated.View>
  );
}

const styles = StyleSheet.create({
  captureBtn: {
    width: 84,
    height: 84,
    borderRadius: 42,
    borderWidth: 5,
    borderColor: '#fff',
    justifyContent: 'center',
    alignItems: 'center',
  },
  captureBtnInner: { width: 68, height: 68, borderRadius: 34, backgroundColor: '#fff' },
  captureBtnInnerActive: { width: 34, height: 34, borderRadius: 8 },
});
