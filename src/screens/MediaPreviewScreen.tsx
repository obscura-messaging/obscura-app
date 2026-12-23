import React, { useEffect, useRef, useState } from 'react';
import { Image, StyleSheet, TouchableOpacity, TouchableWithoutFeedback, View } from 'react-native';
import Video from 'react-native-video';
import { useNavigation } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import type { RootStackParamList, RootStackScreenProps } from '../navigation/types';
import { useTheme } from '../theme';
import { CloseIcon } from '../components/icons';
import { Button, PillSelector, type PillOption } from '../components/ui';
import { CaptionEditor, type CaptionEditorHandle } from '../components/CaptionEditor';
import { DEFAULT_DISPLAY_SECONDS } from '../domain/viewer';
import { discardCapture } from '../state/media';
import { fileUri } from '../utils/files';

const TIMER_OPTIONS: readonly PillOption<number>[] = [
  { label: '3s', value: 3 },
  { label: '5s', value: 5 },
  { label: '10s', value: 10 },
  { label: 'no limit', value: 0 },
];

export function MediaPreviewScreen({ route }: RootStackScreenProps<'MediaPreview'>) {
  const { path, mediaType } = route.params;
  const isVideo = mediaType === 'video';
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const insets = useSafeAreaInsets();
  const { colors, spacing, radius } = useTheme();

  const [duration, setDuration] = useState(DEFAULT_DISPLAY_SECONDS);
  const [captionEditing, setCaptionEditing] = useState(false);
  const captionRef = useRef<CaptionEditorHandle>(null);
  const forwardedToPicker = useRef(false);

  // Clean up the captured temp file if the user discards the preview (X button or system back).
  useEffect(() => {
    const unsubFocus = nav.addListener('focus', () => {
      forwardedToPicker.current = false;
    });
    const unsubRemove = nav.addListener('beforeRemove', () => {
      if (!forwardedToPicker.current) {
        discardCapture(path);
      }
    });
    return () => {
      unsubFocus();
      unsubRemove();
    };
  }, [nav, path]);

  const onChoose = () => {
    forwardedToPicker.current = true;
    const { caption, captionMeta } = captionRef.current?.buildResult() ?? {
      caption: '',
      captionMeta: null,
    };
    nav.navigate('RecipientPicker', {
      path,
      mediaType,
      caption,
      captionMeta,
      displayDuration: duration,
    });
  };

  return (
    <View style={[styles.container, { backgroundColor: colors.bg }]}>
      {/* A tap on the media starts a caption, or dismisses the keyboard. */}
      <TouchableWithoutFeedback
        onPress={() => captionRef.current?.toggleEditing()}
        accessible={false}
      >
        {isVideo ? (
          <Video
            source={{ uri: fileUri(path) }}
            style={StyleSheet.absoluteFill}
            resizeMode="cover"
            repeat
          />
        ) : (
          <Image
            source={{ uri: fileUri(path) }}
            style={StyleSheet.absoluteFill}
            resizeMode="cover"
            fadeDuration={0}
          />
        )}
      </TouchableWithoutFeedback>

      <CaptionEditor ref={captionRef} onEditingChange={setCaptionEditing} />

      <TouchableOpacity
        onPress={() => nav.goBack()}
        style={[
          styles.closeBtn,
          { top: insets.top + spacing.sm, left: spacing.lg, borderRadius: radius.lg },
        ]}
      >
        <CloseIcon size={20} color={colors.text} />
      </TouchableOpacity>

      {!captionEditing && (
        <View
          style={[
            styles.bottom,
            { paddingHorizontal: spacing.lg, paddingBottom: insets.bottom + spacing.xl },
          ]}
          pointerEvents="box-none"
        >
          <PillSelector
            options={TIMER_OPTIONS}
            value={duration}
            onChange={setDuration}
            variant="pills"
            style={{ marginBottom: spacing.lg }}
          />
          <Button label="choose recipients" onPress={onChoose} />
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  container: { flex: 1 },
  closeBtn: {
    position: 'absolute',
    width: 40,
    height: 40,
    backgroundColor: 'rgba(0,0,0,0.5)',
    justifyContent: 'center',
    alignItems: 'center',
    zIndex: 2,
  },
  bottom: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
  },
});
