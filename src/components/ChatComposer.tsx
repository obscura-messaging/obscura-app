import React, { useState } from 'react';
import { StyleSheet, TextInput, TouchableOpacity, View } from 'react-native';
import { reportError } from '../utils/log';
import { useTheme } from '../theme';
import { SendIcon } from './icons';
import { toast } from './Toast';

export interface ChatComposerProps {
  onSend: (content: string) => Promise<void>;
  onTypingChange?: (prevText: string, nextText: string) => void;
}

export function ChatComposer({ onSend, onTypingChange }: ChatComposerProps) {
  const { colors } = useTheme();
  const [text, setText] = useState('');

  const send = async () => {
    if (!text.trim()) return;
    const content = text;
    setText('');
    try {
      await onSend(content);
    } catch (e) {
      setText(current => (current === '' ? content : current));
      toast.error(reportError('message.send', e));
    }
  };

  const handleChangeText = (next: string) => {
    onTypingChange?.(text, next);
    setText(next);
  };

  const canSend = text.trim().length > 0;

  return (
    <View style={[styles.composer, { borderTopColor: colors.border }]}>
      <TextInput
        style={[
          styles.composerInput,
          {
            backgroundColor: colors.surface,
            color: colors.text,
            borderColor: colors.border,
          },
        ]}
        placeholder="Message"
        placeholderTextColor={colors.textDim}
        value={text}
        onChangeText={handleChangeText}
        returnKeyType="send"
        submitBehavior="submit"
        onSubmitEditing={send}
      />
      <TouchableOpacity
        style={[
          styles.sendBtn,
          { backgroundColor: colors.accent },
          !canSend && styles.sendBtnDisabled,
        ]}
        onPress={send}
        disabled={!canSend}
        accessibilityRole="button"
        accessibilityLabel="Send message"
      >
        <SendIcon size={20} color={colors.onAccent} />
      </TouchableOpacity>
    </View>
  );
}

const styles = StyleSheet.create({
  composer: {
    flexDirection: 'row',
    alignItems: 'center',
    padding: 12,
    gap: 8,
    borderTopWidth: StyleSheet.hairlineWidth,
  },
  composerInput: {
    flex: 1,
    borderRadius: 20,
    paddingHorizontal: 16,
    paddingVertical: 10,
    fontSize: 16,
    borderWidth: 1,
  },
  sendBtn: {
    borderRadius: 20,
    width: 40,
    height: 40,
    justifyContent: 'center',
    alignItems: 'center',
  },
  sendBtnDisabled: { opacity: 0.5 },
});
